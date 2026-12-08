import { userMessageContent } from "./annotations";
import type { InlineReference } from "./inlineReferences";
import type { Event, JsonValue } from "./protocol";
import {
  isTerminalTurnStatus,
  sessionTurnChanges,
  startsAutonomousTurn,
} from "./transcript";

export type PathReference = Extract<
  InlineReference,
  { kind: "projectPath" | "externalPath" }
>;

export type DirectoryCandidate =
  { kind: "project"; dir: string } | { kind: "external"; dir: string };

export type DirectoryEntryKind = "file" | "dir";

export interface DirectoryProbeResult {
  missing: boolean;
  truncated: boolean;
  entries: ReadonlyMap<string, DirectoryEntryKind>;
}

export type DirectoryProber = (
  projectRelativeDir: string,
) => Promise<DirectoryProbeResult | null>;

const MAX_PATH_LEN = 4096;
const MAX_COMMAND_LEN = 65_536;
const MAX_OUTPUT_SCAN_LEN = 16_384;
const MAX_PATCH_PATHS = 16;
const MAX_OBSERVED_PER_EVENT = 32;
const MAX_CANDIDATE_DIRS = 16;
const MAX_RESOLVED_CACHE_ENTRIES = 512;
export const DIR_CACHE_TTL_MS = 5_000;

const SERVER_SKIPPED_NAMES = new Set([
  ".git",
  "node_modules",
  "target",
  ".DS_Store",
]);

const SHELL_TOOLS = new Set([
  "bash",
  "shell",
  "shelltoolcall",
  "exec_command",
  "run_terminal_cmd",
  "execute_command",
  "commandexecution",
]);

const FILE_TOUCH_TOOLS = new Set([
  "read",
  "edit",
  "multiedit",
  "write",
  "notebookedit",
  "patch",
  "apply_patch",
  "applypatch",
  "filechange",
  "create_file",
  "edit_file",
  "write_file",
  "replace_in_file",
  "str_replace_editor",
  "readtoolcall",
  "edittoolcall",
  "writetoolcall",
  "createfiletoolcall",
  "applypatchtoolcall",
  "editfiletoolcall",
]);

const SEARCH_DIR_TOOLS = new Set([
  "glob",
  "grep",
  "ls",
  "list_dir",
  "list_directory",
  "find_by_name",
  "grep_search",
  "globtoolcall",
  "greptoolcall",
  "lstoolcall",
]);

const EXTENSION_RE = /\.[A-Za-z][A-Za-z0-9]{0,15}$/;
const PATH_TOKEN_RE =
  /(?:^|[\s"'`([<])((?:[A-Za-z]:\/|\/|\.\.?\/|[A-Za-z0-9_.-]+\/)[^\s"'`()[\]{}<>*?|$;&\\]+)/g;
const TRAILING_LINE_COL_RE = /(?:#L\d+(?:-L?\d+)?|:\d+(?:-\d+)?(?::\d+)?)$/;

export function writeBoundedMap<K, V>(
  map: Map<K, V>,
  key: K,
  value: V,
  max: number,
) {
  map.delete(key);
  map.set(key, value);
  while (map.size > max) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

const driveRoot = /^[A-Za-z]:[\\/]/;
function stripDriveNamespace(path: string): string {
  return path.startsWith("\\\\?\\") && driveRoot.test(path.slice(4))
    ? path.slice(4)
    : path;
}

function absolutePath(path: string) {
  return path.startsWith("/") || driveRoot.test(stripDriveNamespace(path));
}

export function normalizeAbsolutePosix(raw: string): string {
  raw = stripDriveNamespace(raw);
  const drive = driveRoot.test(raw) ? raw.slice(0, 2) : "";
  const parts = (drive ? raw.slice(2).replaceAll("\\", "/") : raw).split("/");
  const stack: string[] = [];
  for (const part of parts) {
    if (!part || part === ".") continue;
    if (part === "..") {
      stack.pop();
    } else {
      stack.push(part);
    }
  }
  return `${drive}/${stack.join("/")}`;
}

function normalizeRelativePosix(raw: string): string | null {
  const parts = raw.split("/");
  const stack: string[] = [];
  for (const part of parts) {
    if (!part || part === ".") continue;
    if (part === "..") {
      if (stack.length === 0) return null;
      stack.pop();
    } else {
      stack.push(part);
    }
  }
  return stack.join("/");
}

function normalizeProjectRoot(projectRoot?: string): string | undefined {
  if (!projectRoot || !absolutePath(projectRoot)) return undefined;
  return normalizeAbsolutePosix(projectRoot);
}

export function classifyAbsoluteDirectory(
  projectRoot: string | undefined,
  rawAbsPath: string,
): DirectoryCandidate {
  const abs = normalizeAbsolutePosix(rawAbsPath);
  const root = normalizeProjectRoot(projectRoot);
  if (!root) return { kind: "external", dir: abs };
  const compare = (value: string) =>
    driveRoot.test(root) ? value.toLowerCase() : value;
  if (compare(abs) === compare(root)) return { kind: "project", dir: "" };
  const prefix = root.endsWith("/") ? root : `${root}/`;
  if (compare(abs).startsWith(compare(prefix))) {
    return { kind: "project", dir: abs.slice(prefix.length) };
  }
  return { kind: "external", dir: abs };
}

function dirKey(candidate: DirectoryCandidate): string {
  return `${candidate.kind}:${candidate.dir}`;
}

function isProjectRootDir(candidate: DirectoryCandidate): boolean {
  return candidate.kind === "project" && candidate.dir === "";
}

export function resolveDirectoryAgainst(
  base: DirectoryCandidate,
  rawTarget: string,
  projectRoot?: string,
): DirectoryCandidate | null {
  rawTarget = stripDriveNamespace(rawTarget);
  const windows =
    driveRoot.test(stripDriveNamespace(projectRoot ?? "")) ||
    driveRoot.test(stripDriveNamespace(base.dir)) ||
    driveRoot.test(rawTarget);
  const trimmed = (
    windows ? rawTarget.replaceAll("\\", "/") : rawTarget
  ).replace(/^[\r\n]+|[\r\n]+$/g, "");
  if (
    !trimmed ||
    trimmed.length > MAX_PATH_LEN ||
    trimmed.includes("\0") ||
    trimmed === "-" ||
    trimmed.startsWith("~")
  ) {
    return null;
  }
  if (absolutePath(trimmed)) {
    return classifyAbsoluteDirectory(projectRoot, trimmed);
  }
  const root = normalizeProjectRoot(projectRoot);
  if (base.kind === "project") {
    if (root) {
      const baseAbs =
        base.dir === ""
          ? root
          : root === "/"
            ? `/${base.dir}`
            : `${root}/${base.dir}`;
      return classifyAbsoluteDirectory(root, `${baseAbs}/${trimmed}`);
    }
    const joined = base.dir ? `${base.dir}/${trimmed}` : trimmed;
    const normalized = normalizeRelativePosix(joined);
    return normalized === null ? null : { kind: "project", dir: normalized };
  }
  return classifyAbsoluteDirectory(root, `${base.dir}/${trimmed}`);
}

interface NormalizedItemPath {
  kind: "projectPath" | "externalPath";
  /** Clean path without trailing slash ("" means project root itself). */
  path: string;
}

function resolveItemAgainst(
  base: DirectoryCandidate,
  rawPath: string,
  projectRoot?: string,
): NormalizedItemPath | null {
  const trimmed = rawPath
    .replace(/^[\r\n]+|[\r\n]+$/g, "")
    .replace(TRAILING_LINE_COL_RE, "");
  if (
    !trimmed ||
    trimmed.length > MAX_PATH_LEN ||
    trimmed.includes("\0") ||
    trimmed.startsWith("~")
  ) {
    return null;
  }
  const candidate = resolveDirectoryAgainst(base, trimmed, projectRoot);
  if (!candidate) return null;
  return candidate.kind === "project"
    ? { kind: "projectPath", path: candidate.dir }
    : { kind: "externalPath", path: candidate.dir };
}

function normalizedInputRecord(
  input: JsonValue | undefined,
): Record<string, JsonValue | undefined> | null {
  if (input && typeof input === "object" && !Array.isArray(input)) {
    return input;
  }
  if (typeof input === "string" && input.length <= 262_144) {
    try {
      const parsed: unknown = JSON.parse(input);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, JsonValue | undefined>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

function extractCommandString(
  map: Record<string, JsonValue | undefined>,
): string | null {
  for (const key of ["command", "cmd"]) {
    const val = map[key];
    if (typeof val === "string") return val;
    if (Array.isArray(val)) {
      const strs = val
        .slice(0, 8)
        .filter((item): item is string => typeof item === "string");
      if (
        strs.length >= 3 &&
        (strs[1] === "-c" || strs[1] === "-lc" || strs[1] === "-ic")
      ) {
        return strs[2];
      }
      if (strs.length > 0) return strs.join(" ");
    }
  }
  return null;
}

type ShellJoinOp = "start" | "seq" | "and" | "or" | "pipe" | "bg";

interface RawShellClause {
  precedingOp: ShellJoinOp;
  followedByPipe: boolean;
  followedByBg: boolean;
  openParens: number;
  text: string;
  closeParens: number;
}

/**
 * Split a shell command across top-level `;`, `\n`, `&&`, `||`, `|`, and
 * background `&` boundaries while tracking leading `(` and trailing `)`
 * subshell depth and join operators per clause.
 */
function splitShellClauses(command: string): RawShellClause[] {
  const rawSegments: Array<{
    precedingOp: ShellJoinOp;
    followedByPipe: boolean;
    followedByBg: boolean;
    raw: string;
  }> = [];
  let start = 0;
  let pendingOp: ShellJoinOp = "start";
  let single = false;
  let double = false;

  const emit = (
    end: number,
    nextOp: ShellJoinOp,
    followedByPipe = false,
    followedByBg = false,
  ) => {
    rawSegments.push({
      precedingOp: pendingOp,
      followedByPipe,
      followedByBg,
      raw: command.slice(start, end),
    });
    pendingOp = nextOp;
  };

  for (let i = 0; i < command.length; i++) {
    const ch = command[i];
    if (single) {
      if (ch === "'") single = false;
      continue;
    }
    if (double) {
      if (ch === "\\") {
        i++;
        continue;
      }
      if (ch === '"') double = false;
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "'") {
      single = true;
      continue;
    }
    if (ch === '"') {
      double = true;
      continue;
    }
    if (ch === ";" || ch === "\n") {
      emit(i, "seq");
      start = i + 1;
      continue;
    }
    if (ch === "&" && command[i + 1] === "&") {
      emit(i, "and");
      i++;
      start = i + 1;
      continue;
    }
    if (ch === "|" && command[i + 1] === "|") {
      emit(i, "or");
      i++;
      start = i + 1;
      continue;
    }
    if (ch === "|") {
      emit(i, "pipe", true, false);
      if (command[i + 1] === "&") i++;
      start = i + 1;
      continue;
    }
    if (
      ch === "&" &&
      command[i - 1] !== ">" &&
      command[i - 1] !== "<" &&
      command[i + 1] !== ">"
    ) {
      emit(i, "bg", false, true);
      start = i + 1;
    }
  }
  if (start <= command.length) {
    emit(command.length, "seq");
  }

  const clauses: RawShellClause[] = [];
  for (const seg of rawSegments) {
    let s = seg.raw.trim();
    if (!s) continue;
    let openParens = 0;
    while (s.startsWith("(")) {
      openParens++;
      s = s.slice(1).trimStart();
    }
    let closeParens = 0;
    // Count unquoted trailing `)` closing subshells at the end of this clause.
    while (s.endsWith(")") && !hasUnclosedQuoteOrEscapedEnd(s)) {
      closeParens++;
      s = s.slice(0, -1).trimEnd();
    }
    clauses.push({
      precedingOp: seg.precedingOp,
      followedByPipe: seg.followedByPipe,
      followedByBg: seg.followedByBg,
      openParens,
      text: s,
      closeParens,
    });
  }
  return clauses;
}

function hasUnclosedQuoteOrEscapedEnd(text: string): boolean {
  let single = false;
  let double = false;
  let escaped = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (single) {
      if (ch === "'") single = false;
      continue;
    }
    if (double) {
      if (ch === "\\") {
        escaped = true;
        continue;
      }
      if (ch === '"') double = false;
      continue;
    }
    if (ch === "\\") {
      // If the backslash escapes the very last character `)`, it is literal.
      if (i === text.length - 2) return true;
      escaped = true;
      continue;
    }
    if (ch === "'") single = true;
    else if (ch === '"') double = true;
  }
  return single || double;
}

function stripLeadingEnvAssignments(clause: string): string {
  let rest = clause.trimStart();
  while (rest) {
    const match = rest.match(/^[A-Za-z_][A-Za-z0-9_]*=(?:'[^']*'|"[^"]*"|\S*)/);
    if (!match) break;
    const after = rest.slice(match[0].length);
    if (!after) return "";
    if (!/^\s/.test(after)) break;
    rest = after.trimStart();
  }
  return rest;
}

function parseShellPathToken(raw: string): string | null {
  let out = "";
  let single = false;
  let double = false;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (single) {
      if (ch === "'") single = false;
      else if (ch === "\0" || ch === "\n") return null;
      else out += ch;
      continue;
    }
    if (double) {
      if (ch === '"') double = false;
      else if (ch === "$" || ch === "`" || ch === "\0" || ch === "\n")
        return null;
      else if (ch === "\\") {
        const next = raw[++i];
        if (next === undefined) return null;
        if (next === '"' || next === "\\" || next === "$" || next === "`") {
          out += next;
        } else {
          out += `\\${next}`;
        }
      } else {
        out += ch;
      }
      continue;
    }
    if (ch === "'") {
      single = true;
      continue;
    }
    if (ch === '"') {
      double = true;
      continue;
    }
    if (ch === "\\") {
      const next = raw[++i];
      if (next === undefined || next === "\n" || next === "\0") return null;
      out += next;
      continue;
    }
    if ("$`*?[]|&;()<>\\\0".includes(ch)) {
      if (ch === ")" && out.length > 0) break;
      return null;
    }
    if (/\s/.test(ch)) break;
    out += ch;
  }
  if (single || double || !out) return null;
  return out;
}

function parseCdTargetFromClause(clause: string): string | null {
  let rest = stripLeadingEnvAssignments(clause);
  if (!rest) return null;
  if (rest.startsWith("builtin ") || rest.startsWith("command ")) {
    rest = rest.replace(/^(?:builtin|command)\s+/, "");
  }
  let afterKeyword: string | null = null;
  if (rest.startsWith("cd") && /^\s/.test(rest.slice(2))) {
    afterKeyword = rest.slice(2).trimStart();
  } else if (rest.startsWith("pushd") && /^\s/.test(rest.slice(5))) {
    afterKeyword = rest.slice(5).trimStart();
  }
  if (afterKeyword === null) return null;

  while (
    (afterKeyword.startsWith("-P") || afterKeyword.startsWith("-L")) &&
    /^\s/.test(afterKeyword.slice(2))
  ) {
    afterKeyword = afterKeyword.slice(2).trimStart();
  }
  if (afterKeyword.startsWith("--") && /^\s/.test(afterKeyword.slice(2))) {
    afterKeyword = afterKeyword.slice(2).trimStart();
  }
  const token = parseShellPathToken(afterKeyword);
  if (!token || token === "-" || token.startsWith("~")) return null;
  return token;
}

function isAbortFallbackClause(rawText: string): boolean {
  const rest = stripLeadingEnvAssignments(rawText);
  return (
    rest === "exit" ||
    /^exit\s/.test(rest) ||
    rest === "return" ||
    /^return\s/.test(rest)
  );
}

function isConditionalGuardClause(rawText: string): boolean {
  let rest = stripLeadingEnvAssignments(rawText);
  while (rest.startsWith("!") && (rest.length === 1 || /^\s/.test(rest[1]))) {
    rest = rest.slice(1).trimStart();
  }
  return (
    rest === "false" ||
    /^false\s/.test(rest) ||
    rest === "[" ||
    /^\[\s/.test(rest) ||
    rest === "[[" ||
    /^\[\[\s/.test(rest) ||
    rest === "test" ||
    /^test\s/.test(rest)
  );
}

function leadingShellWord(
  rawText: string,
): { word: string; rest: string } | null {
  const trimmed = rawText.trimStart();
  const match = trimmed.match(/^([a-z]+)(?:$|[\s;(])/);
  if (!match) return null;
  return {
    word: match[1],
    rest: trimmed.slice(match[1].length).trimStart(),
  };
}

function advanceCompoundState(
  rawText: string,
  state: { ifDepth: number; loopDepth: number; caseDepth: number },
): boolean {
  let cur = rawText.trimStart();
  let touchedCompound =
    state.ifDepth > 0 || state.loopDepth > 0 || state.caseDepth > 0;
  for (let step = 0; step < 4 && cur; step++) {
    const lead = leadingShellWord(cur);
    if (!lead) break;
    const { word, rest } = lead;
    if (word === "then" || word === "else" || word === "do") {
      touchedCompound = true;
      cur = rest;
      continue;
    }
    if (word === "elif") {
      touchedCompound = true;
      break;
    }
    if (word === "if") {
      state.ifDepth++;
      touchedCompound = true;
      break;
    }
    if (word === "fi") {
      touchedCompound = true;
      if (state.ifDepth > 0) state.ifDepth--;
      break;
    }
    if (
      word === "for" ||
      word === "while" ||
      word === "until" ||
      word === "select"
    ) {
      state.loopDepth++;
      touchedCompound = true;
      break;
    }
    if (word === "done") {
      touchedCompound = true;
      if (state.loopDepth > 0) state.loopDepth--;
      break;
    }
    if (word === "case") {
      state.caseDepth++;
      touchedCompound = true;
      break;
    }
    if (word === "esac") {
      touchedCompound = true;
      if (state.caseDepth > 0) state.caseDepth--;
      break;
    }
    break;
  }
  return (
    touchedCompound ||
    state.ifDepth > 0 ||
    state.loopDepth > 0 ||
    state.caseDepth > 0
  );
}

function hasSwallowingOrAhead(clauses: RawShellClause[], idx: number): boolean {
  let relDepth = 0;
  for (let j = idx + 1; j < clauses.length; j++) {
    relDepth -= clauses[j - 1].closeParens;
    const op = clauses[j].precedingOp;
    if (relDepth <= 0 && (op === "seq" || op === "bg")) {
      break;
    }
    if (relDepth <= 0 && op === "or") {
      if (
        clauses[j].openParens > 0 ||
        !isAbortFallbackClause(clauses[j].text)
      ) {
        return true;
      }
    }
    relDepth += clauses[j].openParens;
  }
  return false;
}

export function extractShellCdOutcome(
  command: string,
  initialCwd: DirectoryCandidate,
  hasExplicitToolCwd: boolean,
  projectRoot?: string,
): {
  visitedDirs: DirectoryCandidate[];
  outerCwd: DirectoryCandidate;
  changedOuterCwd: boolean;
} {
  const trimmed = command.trimStart();
  if (!trimmed || trimmed.length > MAX_COMMAND_LEN) {
    return { visitedDirs: [], outerCwd: initialCwd, changedOuterCwd: false };
  }
  const stack: Array<{
    cwd: DirectoryCandidate;
    moved: boolean;
    chainTainted: boolean;
  }> = [{ cwd: initialCwd, moved: false, chainTainted: false }];
  const compoundState = { ifDepth: 0, loopDepth: 0, caseDepth: 0 };
  const visitedDirs: DirectoryCandidate[] = [];
  let changedOuterCwd = false;

  const clauses = splitShellClauses(trimmed);
  for (let i = 0; i < clauses.length; i++) {
    const clause = clauses[i];
    const outerTop = stack[stack.length - 1];
    if (clause.precedingOp === "seq" || clause.precedingOp === "bg") {
      outerTop.chainTainted = false;
    } else if (clause.precedingOp === "or") {
      outerTop.chainTainted = true;
    }

    for (let p = 0; p < clause.openParens; p++) {
      const parent = stack[stack.length - 1];
      stack.push({
        cwd: parent.cwd,
        moved: parent.moved,
        chainTainted: parent.chainTainted,
      });
    }

    const insideCompound = advanceCompoundState(clause.text, compoundState);
    const isPipedOrBg =
      clause.precedingOp === "pipe" ||
      clause.followedByPipe ||
      clause.followedByBg;
    const anyTainted = stack.some((frame) => frame.chainTainted);

    const target =
      !insideCompound &&
      !isPipedOrBg &&
      !anyTainted &&
      !hasSwallowingOrAhead(clauses, i) &&
      clause.text
        ? parseCdTargetFromClause(clause.text)
        : null;

    if (target && target !== ".") {
      const top = stack[stack.length - 1];
      const currentBase = top.cwd;
      const alreadyMovedInThisCommand = top.moved;
      const resolved = resolveDirectoryAgainst(
        currentBase,
        target,
        projectRoot,
      );
      // Stateless shell adapters start each command at projectRoot even after an
      // earlier non-subshell `cd`; push the root-based fallback BEFORE `resolved`
      // so `resolved` lands ahead of it in most-recent-first order.
      if (
        !alreadyMovedInThisCommand &&
        !hasExplicitToolCwd &&
        !absolutePath(target) &&
        !isProjectRootDir(currentBase)
      ) {
        const fromRoot = resolveDirectoryAgainst(
          { kind: "project", dir: "" },
          target,
          projectRoot,
        );
        if (fromRoot && (!resolved || dirKey(fromRoot) !== dirKey(resolved))) {
          visitedDirs.push(fromRoot);
        }
      }
      if (resolved) {
        top.cwd = resolved;
        top.moved = true;
        if (stack.length === 1) changedOuterCwd = true;
        visitedDirs.push(resolved);
      }
    }

    if (clause.text && isConditionalGuardClause(clause.text)) {
      stack[stack.length - 1].chainTainted = true;
    }

    for (let p = 0; p < clause.closeParens; p++) {
      if (stack.length > 1) {
        stack.pop();
      }
    }
  }

  return {
    visitedDirs,
    outerCwd: stack[0].cwd,
    changedOuterCwd,
  };
}

function extractApplyPatchPaths(patch: string): string[] {
  const out: string[] = [];
  const lines = patch.split(/\r?\n/, 256);
  for (const line of lines) {
    for (const prefix of ["*** Update File: ", "*** Add File: ", "+++ b/"]) {
      if (line.startsWith(prefix)) {
        const rest = line.slice(prefix.length).trim();
        if (rest && rest !== "/dev/null") {
          out.push(rest);
          if (out.length >= MAX_PATCH_PATHS) return out;
        }
      }
    }
  }
  return out;
}

function extractObservedPathsFromText(
  rawText: string,
  base: DirectoryCandidate,
  projectRoot?: string,
): NormalizedItemPath[] {
  if (!rawText) return [];
  const sample =
    rawText.length > MAX_OUTPUT_SCAN_LEN
      ? rawText.slice(0, MAX_OUTPUT_SCAN_LEN)
      : rawText;
  const results: NormalizedItemPath[] = [];
  const re = new RegExp(PATH_TOKEN_RE.source, "g");
  const paths = driveRoot.test(stripDriveNamespace(projectRoot ?? ""))
    ? sample.replaceAll("\\", "/")
    : sample;
  for (const match of paths.matchAll(re)) {
    let token = match[1];
    if (!token) continue;
    token = token.replace(/[.,;:!?)]+$/, "");
    const stripped = token.replace(TRAILING_LINE_COL_RE, "");
    if (
      !stripped ||
      (!driveRoot.test(stripped) && /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(stripped))
    )
      continue;
    const isDir = stripped.endsWith("/");
    const last = stripped.split("/").filter(Boolean).at(-1) ?? "";
    if (!isDir && !EXTENSION_RE.test(last) && !last.startsWith(".")) continue;
    if (absolutePath(stripped)) {
      if (!projectRoot) continue;
      const item = resolveItemAgainst(base, stripped, projectRoot);
      if (item && item.kind === "projectPath" && item.path) {
        results.push(item);
      }
    } else {
      const item = resolveItemAgainst(base, stripped, projectRoot);
      if (item && item.path.includes("/")) {
        results.push(item);
      }
    }
    if (results.length >= MAX_OBSERVED_PER_EVENT) break;
  }
  return results;
}

function stringifyToolResultPreview(content: JsonValue): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    const parts: string[] = [];
    let len = 0;
    for (const item of content) {
      if (item && typeof item === "object" && !Array.isArray(item)) {
        const text = item.text;
        if (typeof text === "string") {
          parts.push(text);
          len += text.length;
          if (len >= MAX_OUTPUT_SCAN_LEN) break;
        }
      }
    }
    return parts.join("\n");
  }
  return "";
}

interface TurnPathRecord {
  key: string;
  turnIndex: number;
  startedAt: number;
  endedAt: number;
  firstSeq: number;
  lastSeq: number;
  inheritedCwd: DirectoryCandidate;
  explicitlyResetToRoot: boolean;
  /** Most-recent-first explicit working directories visited in this turn. */
  cdDirs: DirectoryCandidate[];
  /** Most-recent-first user `@directory` references in this turn. */
  userDirs: DirectoryCandidate[];
  /** Ordered map of touched item key -> monotonically increasing touch order. */
  touchedOrder: Map<string, number>;
  /** Most-recent-first confirmed file/dir paths from Read/Edit/Write/TurnChanges/@ref. */
  touchedItems: NormalizedItemPath[];
  /** Lower-confidence paths observed in shell commands or search outputs. */
  observedItems: NormalizedItemPath[];
}

export interface FallbackCutoff {
  readonly maxAt?: number;
  readonly maxSeq?: number;
  readonly tieBreakMaxSeq?: number;
}

export interface SessionPathIndex {
  readonly projectRoot?: string;
  readonly relevantEvents: readonly Event[];
  readonly turns: ReadonlyMap<string, TurnPathRecord>;
  readonly turnOrder: readonly string[];
  readonly seqSet: ReadonlySet<number>;
  readonly sessionCdDirs: readonly DirectoryCandidate[];
  readonly sessionUserDirs: readonly DirectoryCandidate[];
  readonly sessionTouchedOrder: ReadonlyMap<string, number>;
  readonly sessionTouchedItems: readonly NormalizedItemPath[];
  readonly sessionObservedItems: readonly NormalizedItemPath[];
}

function itemKey(item: NormalizedItemPath): string {
  return `${item.kind}:${item.path}`;
}

function prependUniqueDir(
  list: DirectoryCandidate[],
  candidate: DirectoryCandidate,
) {
  if (isProjectRootDir(candidate)) return;
  const key = dirKey(candidate);
  const idx = list.findIndex((entry) => dirKey(entry) === key);
  if (idx >= 0) list.splice(idx, 1);
  list.unshift(candidate);
}

function prependUniqueItem(
  list: NormalizedItemPath[],
  item: NormalizedItemPath,
) {
  if (!item.path) return;
  const key = itemKey(item);
  const idx = list.findIndex((entry) => itemKey(entry) === key);
  if (idx >= 0) list.splice(idx, 1);
  list.unshift(item);
}

function normalizeToolName(rawName: string): string {
  if (rawName.startsWith("mcp__")) {
    const rest = rawName.slice(5);
    const sep = rest.indexOf("__");
    if (sep >= 0) return rest.slice(sep + 2).toLowerCase();
  }
  return rawName.toLowerCase();
}

export function buildSessionPathIndex(
  events: readonly Event[],
  projectRoot?: string,
): SessionPathIndex {
  const root = normalizeProjectRoot(projectRoot);
  const toolOutcomes = new Map<string, { isError: boolean; seq: number }>();
  const toolOutputs = new Map<string, { content: JsonValue; seq: number }>();
  const deniedApprovals = new Map<string, number>();
  const allTurnChanges = sessionTurnChanges(events);
  const relevantEvents: Event[] = [];
  const turnMaxSeqs: number[] = [];

  let pass1Settled = false;
  for (const entry of events) {
    const ev = entry.event;
    const startsTurn =
      ev.kind === "user" ||
      turnMaxSeqs.length === 0 ||
      startsAutonomousTurn(ev, pass1Settled);
    if (startsTurn) {
      turnMaxSeqs.push(entry.seq);
      pass1Settled = ev.kind === "state" && isTerminalTurnStatus(ev.status);
    } else {
      if (entry.seq > turnMaxSeqs[turnMaxSeqs.length - 1]) {
        turnMaxSeqs[turnMaxSeqs.length - 1] = entry.seq;
      }
      if (ev.kind === "state" && isTerminalTurnStatus(ev.status)) {
        pass1Settled = true;
      }
    }
    if (
      isPathRelevantEvent(ev) ||
      (ev.kind === "state" && (isTerminalTurnStatus(ev.status) || startsTurn))
    ) {
      relevantEvents.push(entry);
    }
    if (ev.kind === "tool_result") {
      if (!toolOutcomes.has(ev.id)) {
        toolOutcomes.set(ev.id, { isError: ev.is_error, seq: entry.seq });
        if (!ev.is_error) {
          toolOutputs.set(ev.id, { content: ev.content, seq: entry.seq });
        }
      }
    } else if (ev.kind === "approval_resolved" && !ev.allow) {
      if (!deniedApprovals.has(ev.request_id)) {
        deniedApprovals.set(ev.request_id, entry.seq);
      }
    }
  }

  const turns = new Map<string, TurnPathRecord>();
  const turnOrder: string[] = [];
  const seqSet = new Set<number>();
  const sessionCdDirs: DirectoryCandidate[] = [];
  const sessionUserDirs: DirectoryCandidate[] = [];
  const sessionTouchedOrder = new Map<string, number>();
  const sessionTouchedItems: NormalizedItemPath[] = [];
  const sessionObservedItems: NormalizedItemPath[] = [];

  let persistentCwd: DirectoryCandidate = { kind: "project", dir: "" };
  let currentTurn: TurnPathRecord | null = null;
  let touchCounter = 0;
  const seenToolIds = new Set<string>();

  const recordTouch = (turn: TurnPathRecord, item: NormalizedItemPath) => {
    if (!item.path) return;
    const key = itemKey(item);
    const seq = ++touchCounter;
    turn.touchedOrder.set(key, seq);
    sessionTouchedOrder.set(key, seq);
    prependUniqueItem(turn.touchedItems, item);
    prependUniqueItem(sessionTouchedItems, item);
  };

  const recordObserved = (turn: TurnPathRecord, item: NormalizedItemPath) => {
    if (!item.path) return;
    prependUniqueItem(turn.observedItems, item);
    prependUniqueItem(sessionObservedItems, item);
  };

  const recordCd = (turn: TurnPathRecord, dir: DirectoryCandidate) => {
    if (isProjectRootDir(dir)) {
      turn.explicitlyResetToRoot = true;
      return;
    }
    turn.explicitlyResetToRoot = false;
    prependUniqueDir(turn.cdDirs, dir);
    prependUniqueDir(sessionCdDirs, dir);
  };

  const recordUserDir = (turn: TurnPathRecord, dir: DirectoryCandidate) => {
    if (!isProjectRootDir(dir)) turn.explicitlyResetToRoot = false;
    prependUniqueDir(turn.userDirs, dir);
    prependUniqueDir(sessionUserDirs, dir);
  };

  const processToolLike = (
    turn: TurnPathRecord,
    rawName: string,
    rawInput: JsonValue,
    output: JsonValue | undefined,
  ) => {
    const lower = normalizeToolName(rawName);
    if (lower === "exitworktree" || lower === "exit_worktree") {
      persistentCwd = { kind: "project", dir: "" };
      turn.explicitlyResetToRoot = true;
      return;
    }

    const map = normalizedInputRecord(rawInput);
    if (!map) return;

    if (lower === "enterworktree" || lower === "enter_worktree") {
      for (const key of [
        "path",
        "worktree_path",
        "worktreePath",
        "directory",
        "cwd",
      ]) {
        const val = map[key];
        if (typeof val === "string") {
          const resolved = resolveDirectoryAgainst(persistentCwd, val, root);
          if (resolved) {
            persistentCwd = resolved;
            recordCd(turn, resolved);
          }
        }
      }
      const name = map.name;
      if (
        typeof name === "string" &&
        name &&
        !name.includes("/") &&
        !name.includes("\\") &&
        !name.includes("\0") &&
        name !== "." &&
        name !== ".."
      ) {
        const resolved = resolveDirectoryAgainst(
          persistentCwd,
          `.claude/worktrees/${name}`,
          root,
        );
        if (resolved) {
          persistentCwd = resolved;
          recordCd(turn, resolved);
        }
      }
      return;
    }

    const activeBase = turn.explicitlyResetToRoot
      ? { kind: "project" as const, dir: "" }
      : (turn.cdDirs[0] ?? persistentCwd);

    if (SHELL_TOOLS.has(lower)) {
      let explicitCwd: DirectoryCandidate | null = null;
      for (const key of [
        "workdir",
        "workingDirectory",
        "working_directory",
        "cwd",
      ]) {
        const raw = map[key];
        if (typeof raw === "string") {
          explicitCwd = resolveDirectoryAgainst(persistentCwd, raw, root);
          if (explicitCwd) break;
        }
      }
      if (explicitCwd) {
        recordCd(turn, explicitCwd);
        persistentCwd = explicitCwd;
      }

      const commandBase = explicitCwd ?? persistentCwd;
      const cmdText = extractCommandString(map);
      let effectiveCmdBase = commandBase;
      if (cmdText) {
        const cdOutcome = extractShellCdOutcome(
          cmdText,
          commandBase,
          explicitCwd !== null,
          root,
        );
        // Visit in execution order so the last `cd` ends up at index 0.
        for (const dir of cdOutcome.visitedDirs) {
          recordCd(turn, dir);
          effectiveCmdBase = dir;
        }
        if (cdOutcome.changedOuterCwd) {
          persistentCwd = cdOutcome.outerCwd;
        }
        for (const obs of extractObservedPathsFromText(
          cmdText,
          effectiveCmdBase,
          root,
        )) {
          recordObserved(turn, obs);
        }
      }
      if (output !== undefined) {
        for (const obs of extractObservedPathsFromText(
          stringifyToolResultPreview(output),
          effectiveCmdBase,
          root,
        )) {
          recordObserved(turn, obs);
        }
      }
      return;
    }

    if (FILE_TOUCH_TOOLS.has(lower)) {
      const recordResolvedFile = (raw: string) => {
        const item = resolveItemAgainst(activeBase, raw, root);
        if (item) recordTouch(turn, item);
        if (!absolutePath(raw) && !isProjectRootDir(activeBase)) {
          const fromRoot = resolveItemAgainst(
            { kind: "project", dir: "" },
            raw,
            root,
          );
          if (fromRoot && (!item || itemKey(fromRoot) !== itemKey(item))) {
            recordObserved(turn, fromRoot);
          }
        }
      };

      for (const key of [
        "file_path",
        "filePath",
        "path",
        "notebook_path",
        "target_file",
        "targetFile",
      ]) {
        const val = map[key];
        if (typeof val === "string") recordResolvedFile(val);
      }
      for (const arrayKey of ["changes", "files", "edits"]) {
        const arr = map[arrayKey];
        if (Array.isArray(arr)) {
          for (const entry of arr.slice(0, MAX_PATCH_PATHS)) {
            if (typeof entry === "string") {
              recordResolvedFile(entry);
            } else if (
              entry &&
              typeof entry === "object" &&
              !Array.isArray(entry)
            ) {
              const raw = entry.path ?? entry.file_path ?? entry.filePath;
              if (typeof raw === "string") recordResolvedFile(raw);
            }
          }
        }
      }
      for (const patchKey of ["patch", "input", "diff"]) {
        const patch = map[patchKey];
        if (typeof patch === "string") {
          for (const raw of extractApplyPatchPaths(patch)) {
            recordResolvedFile(raw);
          }
        }
      }
      return;
    }

    if (SEARCH_DIR_TOOLS.has(lower)) {
      for (const key of ["path", "directory", "dir", "cwd"]) {
        const raw = map[key];
        if (typeof raw === "string") {
          const last = raw.split("/").filter(Boolean).at(-1) ?? "";
          const looksLikeFile = !raw.endsWith("/") && EXTENSION_RE.test(last);
          if (looksLikeFile) {
            const item = resolveItemAgainst(activeBase, raw, root);
            if (item) recordTouch(turn, item);
          } else {
            const dir = resolveDirectoryAgainst(activeBase, raw, root);
            if (dir && !isProjectRootDir(dir)) {
              prependUniqueDir(turn.cdDirs, dir);
              prependUniqueDir(sessionCdDirs, dir);
            }
          }
        }
      }
      if (output !== undefined) {
        for (const obs of extractObservedPathsFromText(
          stringifyToolResultPreview(output),
          activeBase,
          root,
        )) {
          recordObserved(turn, obs);
        }
      }
      return;
    }

    if (output !== undefined) {
      for (const obs of extractObservedPathsFromText(
        stringifyToolResultPreview(output),
        activeBase,
        root,
      )) {
        recordObserved(turn, obs);
      }
    }
  };

  let pass2Settled = false;
  for (const entry of events) {
    seqSet.add(entry.seq);
    const ev = entry.event;
    if (
      ev.kind === "user" ||
      !currentTurn ||
      startsAutonomousTurn(ev, pass2Settled)
    ) {
      const key = `${entry.session_id}:${entry.seq}`;
      currentTurn = {
        key,
        turnIndex: turnOrder.length,
        startedAt: entry.at,
        endedAt: entry.at,
        firstSeq: entry.seq,
        lastSeq: entry.seq,
        inheritedCwd: persistentCwd,
        explicitlyResetToRoot: false,
        cdDirs: [],
        userDirs: [],
        touchedOrder: new Map(),
        touchedItems: [],
        observedItems: [],
      };
      turns.set(key, currentTurn);
      turnOrder.push(key);
      pass2Settled = ev.kind === "state" && isTerminalTurnStatus(ev.status);
    } else {
      if (entry.at > currentTurn.endedAt) currentTurn.endedAt = entry.at;
      if (entry.seq > currentTurn.lastSeq) currentTurn.lastSeq = entry.seq;
      if (ev.kind === "state" && isTerminalTurnStatus(ev.status)) {
        pass2Settled = true;
      }
    }

    const currentTurnMaxSeq =
      turnMaxSeqs[currentTurn.turnIndex] ?? currentTurn.lastSeq;

    if (ev.kind === "user" || ev.kind === "queued_message_sent") {
      const parsed = userMessageContent(ev.text);
      for (const ref of parsed.references) {
        if (ref.attachmentKind || ref.sessionRef) continue;
        if (ref.directory) {
          const dir = resolveDirectoryAgainst(
            { kind: "project", dir: "" },
            ref.path,
            root,
          );
          if (dir) recordUserDir(currentTurn, dir);
          const item = resolveItemAgainst(
            { kind: "project", dir: "" },
            ref.path,
            root,
          );
          if (item) recordTouch(currentTurn, item);
        } else {
          const item = resolveItemAgainst(
            { kind: "project", dir: "" },
            ref.path,
            root,
          );
          if (item) recordTouch(currentTurn, item);
        }
      }
    } else if (ev.kind === "tool") {
      if (seenToolIds.has(ev.id)) continue;
      seenToolIds.add(ev.id);
      const outcome = toolOutcomes.get(ev.id);
      if (outcome && outcome.seq <= currentTurnMaxSeq && outcome.isError) {
        continue;
      }
      const output = toolOutputs.get(ev.id);
      processToolLike(
        currentTurn,
        ev.name,
        ev.input,
        output && output.seq <= currentTurnMaxSeq ? output.content : undefined,
      );
    } else if (ev.kind === "approval") {
      const deniedSeq = deniedApprovals.get(ev.request_id);
      if (deniedSeq !== undefined && deniedSeq <= currentTurnMaxSeq) continue;
      if (ev.tool_use_id && seenToolIds.has(ev.tool_use_id)) continue;
      processToolLike(currentTurn, ev.tool, ev.input, undefined);
    } else if (ev.kind === "turn_changes") {
      // Cross-turn status updates (e.g. `UndoTurnChanges` appending `unknown`
      // then `reverted` after a later autonomous report) belong to the
      // originating `request_id` turn and must not attribute the earlier turn's
      // paths to the later turn, even on a paginated tail page whose `firstSeq`
      // is the `unknown` transition.
      const record = allTurnChanges.get(ev.changes.request_id);
      if (!record || record.firstSeq !== entry.seq) continue;
      if (
        pass2Settled ||
        ev.changes.undo === "reverted" ||
        (ev.changes.undo === "unknown" &&
          (!ev.changes.interrupted ||
            record.latest.changes.undo === "reverted"))
      ) {
        continue;
      }
      for (const change of record.latest.changes.summary.entries) {
        if (change.status === "D" || change.status === "deleted") continue;
        const item = resolveItemAgainst(
          { kind: "project", dir: "" },
          change.path,
          root,
        );
        if (item) recordTouch(currentTurn, item);
      }
    }
  }

  return {
    projectRoot: root,
    relevantEvents,
    turns,
    turnOrder,
    seqSet,
    sessionCdDirs,
    sessionUserDirs,
    sessionTouchedOrder,
    sessionTouchedItems,
    sessionObservedItems,
  };
}

function isPathRelevantEvent(event: Event["event"]): boolean {
  return (
    event.kind === "user" ||
    event.kind === "queued_message_sent" ||
    event.kind === "tool" ||
    event.kind === "tool_result" ||
    event.kind === "approval" ||
    event.kind === "approval_resolved" ||
    event.kind === "turn_changes"
  );
}

function lastTurnSettled(events: readonly Event[]): boolean {
  let settled = false;
  let hasTurn = false;
  for (const entry of events) {
    const ev = entry.event;
    if (ev.kind === "user" || !hasTurn || startsAutonomousTurn(ev, settled)) {
      hasTurn = true;
      settled = ev.kind === "state" && isTerminalTurnStatus(ev.status);
    } else if (ev.kind === "state" && isTerminalTurnStatus(ev.status)) {
      settled = true;
    }
  }
  return settled;
}

/**
 * Incremental reader that reuses the same `SessionPathIndex` reference across
 * streaming `text`, `progress`, `usage`, and `state` updates when no path,
 * tool, or autonomous-turn boundary events changed.
 */
export function createSessionPathIndexReader() {
  let prevEvents: readonly Event[] = [];
  let prevRoot: string | undefined;
  let prevSettled = false;
  let cached: SessionPathIndex | null = null;

  return (events: readonly Event[], projectRoot?: string): SessionPathIndex => {
    const normalizedRoot = normalizeProjectRoot(projectRoot);
    if (
      cached &&
      prevRoot === normalizedRoot &&
      events.length >= prevEvents.length
    ) {
      let prefixMatches = true;
      for (let i = 0; i < prevEvents.length; i++) {
        if (events[i] !== prevEvents[i]) {
          prefixMatches = false;
          break;
        }
      }
      if (prefixMatches) {
        let hasRelevantDelta = false;
        let settled = prevSettled;
        // The very first event establishes the initial turn key even if it is text.
        if (prevEvents.length === 0 && events.length > 0) {
          hasRelevantDelta = true;
        } else {
          for (let i = prevEvents.length; i < events.length; i++) {
            const ev = events[i].event;
            if (isPathRelevantEvent(ev) || startsAutonomousTurn(ev, settled)) {
              hasRelevantDelta = true;
              break;
            }
            if (ev.kind === "state" && isTerminalTurnStatus(ev.status)) {
              settled = true;
            }
          }
        }
        if (!hasRelevantDelta) {
          prevEvents = events;
          prevSettled = settled;
          return cached;
        }
      }
    }

    cached = buildSessionPathIndex(events, normalizedRoot);
    prevEvents = events;
    prevRoot = normalizedRoot;
    prevSettled = lastTurnSettled(events);
    return cached;
  };
}

interface CandidateTarget {
  baseDir: DirectoryCandidate;
  ref: PathReference;
  normKey: string;
  activeInTurn: boolean;
}

function buildCandidateRef(
  base: DirectoryCandidate,
  cleanRelNoSlash: string,
  isDirectory: boolean,
  line?: string,
): CandidateTarget {
  if (base.kind === "project") {
    const joined = base.dir
      ? `${base.dir}/${cleanRelNoSlash}`
      : cleanRelNoSlash;
    return {
      baseDir: base,
      ref: {
        kind: "projectPath",
        path: isDirectory ? `${joined}/` : joined,
        ...(line ? { line } : {}),
      },
      normKey: `projectPath:${joined}`,
      activeInTurn: false,
    };
  }
  const joined =
    base.dir === "/" ? `/${cleanRelNoSlash}` : `${base.dir}/${cleanRelNoSlash}`;
  return {
    baseDir: base,
    ref: {
      kind: "externalPath",
      path: isDirectory ? `${joined}/` : joined,
      ...(line ? { line } : {}),
    },
    normKey: `externalPath:${joined}`,
    activeInTurn: false,
  };
}

function suffixMatchedDirs(
  items: readonly NormalizedItemPath[],
  cleanRelNoSlash: string,
): DirectoryCandidate[] {
  const suffix = `/${cleanRelNoSlash}`;
  const out: DirectoryCandidate[] = [];
  const seen = new Set<string>();
  for (const item of items) {
    if (!item.path.endsWith(suffix)) continue;
    const prefix = item.path.slice(0, item.path.length - suffix.length);
    if (!prefix) continue;
    const dir: DirectoryCandidate =
      item.kind === "projectPath"
        ? { kind: "project", dir: prefix }
        : { kind: "external", dir: prefix };
    const key = dirKey(dir);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(dir);
  }
  return out;
}

function resolveFallbackCutoff(
  index: SessionPathIndex,
  fallbackIndex: SessionPathIndex | undefined,
  turn: TurnPathRecord | undefined,
  fallbackCutoffs?: ReadonlyMap<string, FallbackCutoff>,
): FallbackCutoff | undefined {
  if (!fallbackIndex) return undefined;
  const effectiveTurn =
    turn ??
    (index.turnOrder.length > 0
      ? index.turns.get(index.turnOrder[index.turnOrder.length - 1])
      : undefined);
  if (!effectiveTurn) return fallbackCutoffs?.get("");
  const explicit = fallbackCutoffs?.get(effectiveTurn.key);
  const maxAt =
    explicit?.maxAt ??
    (effectiveTurn.startedAt > 0
      ? effectiveTurn.startedAt
      : effectiveTurn.endedAt > 0
        ? effectiveTurn.endedAt
        : undefined);
  let sharesSeq = false;
  for (const seq of index.seqSet) {
    if (fallbackIndex.seqSet.has(seq)) {
      sharesSeq = true;
      break;
    }
  }
  const tieBreakMaxSeq = !sharesSeq ? effectiveTurn.firstSeq : undefined;
  if (
    maxAt === undefined &&
    explicit?.maxSeq === undefined &&
    tieBreakMaxSeq === undefined
  ) {
    return undefined;
  }
  return {
    maxAt,
    maxSeq: explicit?.maxSeq,
    tieBreakMaxSeq,
  };
}

function isFallbackRecordAllowed(
  record: { readonly seq: number; readonly at: number },
  cutoff: FallbackCutoff | undefined,
): boolean {
  if (!cutoff) return true;
  if (cutoff.maxSeq !== undefined && record.seq > cutoff.maxSeq) {
    return false;
  }
  if (cutoff.maxAt !== undefined && record.at > 0) {
    if (record.at > cutoff.maxAt) return false;
    if (
      cutoff.tieBreakMaxSeq !== undefined &&
      record.at === cutoff.maxAt &&
      record.seq > cutoff.tieBreakMaxSeq
    ) {
      return false;
    }
  }
  return true;
}

const MAX_BOUNDED_FALLBACK_CACHE = 32;
const boundedFallbackCache = new WeakMap<
  SessionPathIndex,
  Map<string, SessionPathIndex>
>();

function getBoundedFallbackIndex(
  fallbackIndex: SessionPathIndex | undefined,
  cutoff: FallbackCutoff | undefined,
): SessionPathIndex | undefined {
  if (!fallbackIndex) return undefined;
  if (!cutoff) return fallbackIndex;
  let perIndex = boundedFallbackCache.get(fallbackIndex);
  const cacheKey = `${cutoff.maxSeq ?? ""}\0${cutoff.maxAt ?? ""}\0${cutoff.tieBreakMaxSeq ?? ""}`;
  if (perIndex) {
    const hit = perIndex.get(cacheKey);
    if (hit) return hit;
  } else {
    perIndex = new Map();
    boundedFallbackCache.set(fallbackIndex, perIndex);
  }
  const allowed = fallbackIndex.relevantEvents.filter((entry) =>
    isFallbackRecordAllowed(entry, cutoff),
  );
  const bounded =
    allowed.length === fallbackIndex.relevantEvents.length
      ? fallbackIndex
      : buildSessionPathIndex(allowed, fallbackIndex.projectRoot);
  writeBoundedMap(perIndex, cacheKey, bounded, MAX_BOUNDED_FALLBACK_CACHE);
  return bounded;
}

function collectCandidateTargets(
  index: SessionPathIndex,
  fallbackIndex: SessionPathIndex | undefined,
  fallbackCutoffs: ReadonlyMap<string, FallbackCutoff> | undefined,
  cleanRelNoSlash: string,
  isDirectory: boolean,
  line: string | undefined,
  turnKey: string | undefined,
): {
  turn: TurnPathRecord | undefined;
  boundedFallback: SessionPathIndex | undefined;
  rootTarget: CandidateTarget;
  candidates: CandidateTarget[];
} {
  const rootTarget = buildCandidateRef(
    { kind: "project", dir: "" },
    cleanRelNoSlash,
    isDirectory,
    line,
  );
  const turn = turnKey ? index.turns.get(turnKey) : undefined;
  const fallbackCutoff = resolveFallbackCutoff(
    index,
    fallbackIndex,
    turn,
    fallbackCutoffs,
  );
  const boundedFallback = getBoundedFallbackIndex(
    fallbackIndex,
    fallbackCutoff,
  );
  const orderedDirs: Array<{ dir: DirectoryCandidate; activeInTurn: boolean }> =
    [];
  const seenDirs = new Set<string>();

  const pushDir = (dir: DirectoryCandidate, activeInTurn: boolean) => {
    if (isProjectRootDir(dir)) return;
    if (orderedDirs.length >= MAX_CANDIDATE_DIRS) return;
    const key = dirKey(dir);
    if (seenDirs.has(key)) return;
    seenDirs.add(key);
    orderedDirs.push({ dir, activeInTurn });
  };

  if (turn) {
    const turnStayActive = !turn.explicitlyResetToRoot;
    for (const dir of turn.cdDirs) pushDir(dir, turnStayActive);
    for (const dir of turn.userDirs) pushDir(dir, turnStayActive);
    if (!isProjectRootDir(turn.inheritedCwd)) {
      pushDir(turn.inheritedCwd, turnStayActive);
    }
    for (const dir of suffixMatchedDirs(turn.touchedItems, cleanRelNoSlash)) {
      pushDir(dir, turnStayActive);
    }
    for (const dir of suffixMatchedDirs(turn.observedItems, cleanRelNoSlash)) {
      pushDir(dir, false);
    }

    for (let i = turn.turnIndex - 1; i >= 0; i--) {
      const earlier = index.turns.get(index.turnOrder[i]);
      if (!earlier) continue;
      for (const dir of earlier.cdDirs) pushDir(dir, false);
      for (const dir of earlier.userDirs) pushDir(dir, false);
      for (const dir of suffixMatchedDirs(
        earlier.touchedItems,
        cleanRelNoSlash,
      )) {
        pushDir(dir, false);
      }
      for (const dir of suffixMatchedDirs(
        earlier.observedItems,
        cleanRelNoSlash,
      )) {
        pushDir(dir, false);
      }
    }
  } else {
    for (const dir of index.sessionCdDirs) pushDir(dir, true);
    for (const dir of index.sessionUserDirs) pushDir(dir, true);
    for (const dir of suffixMatchedDirs(
      index.sessionTouchedItems,
      cleanRelNoSlash,
    )) {
      pushDir(dir, false);
    }
    for (const dir of suffixMatchedDirs(
      index.sessionObservedItems,
      cleanRelNoSlash,
    )) {
      pushDir(dir, false);
    }
  }

  if (boundedFallback) {
    for (const dir of boundedFallback.sessionCdDirs) pushDir(dir, false);
    for (const dir of boundedFallback.sessionUserDirs) pushDir(dir, false);
    for (const dir of suffixMatchedDirs(
      boundedFallback.sessionTouchedItems,
      cleanRelNoSlash,
    )) {
      pushDir(dir, false);
    }
    for (const dir of suffixMatchedDirs(
      boundedFallback.sessionObservedItems,
      cleanRelNoSlash,
    )) {
      pushDir(dir, false);
    }
  }

  const candidates = orderedDirs.map(({ dir, activeInTurn }) => {
    const built = buildCandidateRef(dir, cleanRelNoSlash, isDirectory, line);
    built.activeInTurn = activeInTurn;
    return built;
  });

  return { turn, boundedFallback, rootTarget, candidates };
}

function parseCleanRelativeReference(
  reference: PathReference,
): { cleanRelNoSlash: string; isDirectory: boolean } | null {
  if (reference.kind !== "projectPath") return null;
  const isDirectory = reference.path.endsWith("/");
  const stripped = reference.path.replace(/\/+$/, "");
  const cleanRelNoSlash = normalizeRelativePosix(stripped);
  if (!cleanRelNoSlash) return null;
  return { cleanRelNoSlash, isDirectory };
}

function latestTouchOrderInIndex(
  index: SessionPathIndex,
  turn: TurnPathRecord | undefined,
  normKey: string,
): number | undefined {
  if (!turn) {
    return index.sessionTouchedOrder.get(normKey);
  }
  for (let i = turn.turnIndex; i >= 0; i--) {
    const rec = index.turns.get(index.turnOrder[i]);
    const order = rec?.touchedOrder.get(normKey);
    if (order !== undefined) return order;
  }
  return undefined;
}

function hasTouchedUpToTurn(
  index: SessionPathIndex,
  boundedFallback: SessionPathIndex | undefined,
  turn: TurnPathRecord | undefined,
  normKey: string,
): boolean {
  if (latestTouchOrderInIndex(index, turn, normKey) !== undefined) {
    return true;
  }
  return boundedFallback?.sessionTouchedOrder.has(normKey) ?? false;
}

function resolveSynchronously(
  reference: PathReference,
  index: SessionPathIndex,
  fallbackIndex: SessionPathIndex | undefined,
  fallbackCutoffs: ReadonlyMap<string, FallbackCutoff> | undefined,
  hasDiskProber: boolean,
  turnKey?: string,
): PathReference {
  const parsed = parseCleanRelativeReference(reference);
  if (!parsed) return reference;
  const { cleanRelNoSlash, isDirectory } = parsed;
  const { turn, boundedFallback, rootTarget, candidates } =
    collectCandidateTargets(
      index,
      fallbackIndex,
      fallbackCutoffs,
      cleanRelNoSlash,
      isDirectory,
      reference.line,
      turnKey,
    );
  if (candidates.length === 0) return reference;

  const isAlreadyPrefixed = (cand: CandidateTarget) =>
    cand.baseDir.kind === "project" &&
    (cleanRelNoSlash === cand.baseDir.dir ||
      cleanRelNoSlash.startsWith(`${cand.baseDir.dir}/`));

  if (turn) {
    const rootTurnOrder = turn.touchedOrder.get(rootTarget.normKey);
    let bestCand: CandidateTarget | null = null;
    let bestOrder = -1;
    for (const cand of candidates) {
      if (isAlreadyPrefixed(cand)) continue;
      const order = turn.touchedOrder.get(cand.normKey);
      if (order !== undefined && order > bestOrder) {
        bestOrder = order;
        bestCand = cand;
      }
    }
    if (
      bestCand &&
      (rootTurnOrder === undefined || bestOrder > rootTurnOrder)
    ) {
      return bestCand.ref;
    }
    if (rootTurnOrder !== undefined) return reference;
  }

  if (
    !turn?.explicitlyResetToRoot &&
    !hasTouchedUpToTurn(index, boundedFallback, turn, rootTarget.normKey)
  ) {
    for (const cand of candidates) {
      if (isAlreadyPrefixed(cand)) continue;
      if (hasTouchedUpToTurn(index, boundedFallback, turn, cand.normKey)) {
        return cand.ref;
      }
    }
  }

  // Without a disk prober, fall back to the active working directory in this turn
  // (unless the relative path already carries that directory prefix).
  if (!hasDiskProber) {
    const active = candidates.find(
      (cand) => cand.activeInTurn && !isAlreadyPrefixed(cand),
    );
    if (active) return active.ref;
  }

  return reference;
}

type ExistenceStatus = "exists" | "missing" | "unknown";

async function probeTargetExistence(
  target: CandidateTarget,
  isDirectory: boolean,
  probeDir: DirectoryProber,
  index: SessionPathIndex,
  boundedFallback: SessionPathIndex | undefined,
  turn: TurnPathRecord | undefined,
): Promise<ExistenceStatus> {
  if (target.ref.kind === "externalPath") {
    if (hasTouchedUpToTurn(index, boundedFallback, turn, target.normKey)) {
      return "exists";
    }
    return "unknown";
  }

  const clean = target.ref.path.replace(/\/+$/, "");
  const slash = clean.lastIndexOf("/");
  const parentDir = slash >= 0 ? clean.slice(0, slash) : "";
  const baseName = slash >= 0 ? clean.slice(slash + 1) : clean;
  if (!baseName) return "unknown";
  if (SERVER_SKIPPED_NAMES.has(baseName)) {
    return hasTouchedUpToTurn(index, boundedFallback, turn, target.normKey)
      ? "exists"
      : "unknown";
  }

  const listing = await probeDir(parentDir);
  if (!listing) return "unknown";
  if (listing.missing) return "missing";
  const found = listing.entries.get(baseName);
  if (found !== undefined) {
    if (isDirectory) return found === "dir" ? "exists" : "missing";
    return found === "file" ? "exists" : "missing";
  }
  return listing.truncated ? "unknown" : "missing";
}

export interface SessionPathResolver {
  resolveSync: (reference: PathReference, turnKey?: string) => PathReference;
  resolve: (
    reference: PathReference,
    turnKey?: string,
  ) => PathReference | Promise<PathReference>;
}

export function createSessionPathResolver(options: {
  index: SessionPathIndex;
  fallbackIndex?: SessionPathIndex;
  fallbackCutoffs?: ReadonlyMap<string, FallbackCutoff>;
  probeDir?: DirectoryProber;
}): SessionPathResolver {
  const { index, fallbackIndex, fallbackCutoffs, probeDir } = options;
  const resolvedCache = new Map<
    string,
    { ref: PathReference; expiresAt: number }
  >();

  const resolveSync = (
    reference: PathReference,
    turnKey?: string,
  ): PathReference => {
    if (reference.kind !== "projectPath") return reference;
    const cacheKey = `${turnKey ?? ""}\0${reference.path}\0${reference.line ?? ""}`;
    const cached = resolvedCache.get(cacheKey);
    if (cached && cached.expiresAt > Date.now()) {
      return cached.ref;
    }
    return resolveSynchronously(
      reference,
      index,
      fallbackIndex,
      fallbackCutoffs,
      probeDir !== undefined,
      turnKey,
    );
  };

  const resolve = (
    reference: PathReference,
    turnKey?: string,
  ): PathReference | Promise<PathReference> => {
    if (reference.kind !== "projectPath") return reference;
    const parsed = parseCleanRelativeReference(reference);
    if (!parsed) return reference;

    const cacheKey = `${turnKey ?? ""}\0${reference.path}\0${reference.line ?? ""}`;
    const now = Date.now();
    const cached = resolvedCache.get(cacheKey);
    if (cached && cached.expiresAt > now) {
      return cached.ref;
    }

    const { cleanRelNoSlash, isDirectory } = parsed;
    const { turn, boundedFallback, rootTarget, candidates } =
      collectCandidateTargets(
        index,
        fallbackIndex,
        fallbackCutoffs,
        cleanRelNoSlash,
        isDirectory,
        reference.line,
        turnKey,
      );
    if (candidates.length === 0 || !probeDir) {
      return resolveSynchronously(
        reference,
        index,
        fallbackIndex,
        fallbackCutoffs,
        probeDir !== undefined,
        turnKey,
      );
    }

    return (async (): Promise<PathReference> => {
      const [rootStatus, ...candStatuses] = await Promise.all([
        probeTargetExistence(
          rootTarget,
          isDirectory,
          probeDir,
          index,
          boundedFallback,
          turn,
        ),
        ...candidates.map((cand) =>
          probeTargetExistence(
            cand,
            isDirectory,
            probeDir,
            index,
            boundedFallback,
            turn,
          ),
        ),
      ]);

      const remember = (chosen: PathReference) => {
        writeBoundedMap(
          resolvedCache,
          cacheKey,
          { ref: chosen, expiresAt: Date.now() + DIR_CACHE_TTL_MS },
          MAX_RESOLVED_CACHE_ENTRIES,
        );
        return chosen;
      };

      const existingCands = candidates.filter(
        (_, idx) => candStatuses[idx] === "exists",
      );

      // 1. Root is missing on disk and at least one session candidate exists.
      if (rootStatus === "missing" && existingCands.length > 0) {
        return remember(existingCands[0].ref);
      }

      // 2. Root exists on disk and no session candidate exists.
      if (rootStatus === "exists" && existingCands.length === 0) {
        return remember(reference);
      }

      // 3. Both workspace root and at least one candidate exist on disk.
      if (rootStatus === "exists" && existingCands.length > 0) {
        if (turn) {
          const rootTurnOrder = turn.touchedOrder.get(rootTarget.normKey);
          let bestTurnCand: CandidateTarget | null = null;
          let bestTurnOrder = -1;
          for (const cand of existingCands) {
            const order = turn.touchedOrder.get(cand.normKey);
            if (order !== undefined && order > bestTurnOrder) {
              bestTurnOrder = order;
              bestTurnCand = cand;
            }
          }
          if (
            bestTurnCand &&
            (rootTurnOrder === undefined || bestTurnOrder > rootTurnOrder)
          ) {
            return remember(bestTurnCand.ref);
          }
          if (rootTurnOrder !== undefined) {
            return remember(reference);
          }
        }

        const activeExisting = existingCands.find((cand) => cand.activeInTurn);
        if (activeExisting) {
          return remember(activeExisting.ref);
        }

        if (
          !turn?.explicitlyResetToRoot &&
          !hasTouchedUpToTurn(index, boundedFallback, turn, rootTarget.normKey)
        ) {
          const touchedEarlier = existingCands.find((cand) =>
            hasTouchedUpToTurn(index, boundedFallback, turn, cand.normKey),
          );
          if (touchedEarlier) {
            return remember(touchedEarlier.ref);
          }
        }

        return remember(reference);
      }

      // 4. Root is missing and no project candidate existed; if the active turn
      // explicitly entered an external directory (outside projectRoot), use it.
      if (rootStatus === "missing") {
        const activeExternal = candidates.find(
          (cand, idx) =>
            cand.ref.kind === "externalPath" &&
            cand.activeInTurn &&
            candStatuses[idx] === "unknown",
        );
        if (activeExternal) {
          return remember(activeExternal.ref);
        }
        return remember(reference);
      }

      // 5. Probe unavailable (e.g. disconnected): fall back without caching.
      return resolveSynchronously(
        reference,
        index,
        fallbackIndex,
        fallbackCutoffs,
        false,
        turnKey,
      );
    })();
  };

  return { resolveSync, resolve };
}
