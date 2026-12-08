import type { PathSyntax } from "./protocol";

export const MAX_TERMINAL_RECENT_DIRS = 12;
const MAX_STORED_RAW_DIRS = 16;
const MAX_TERMINAL_DIR_SCOPES = 64;
const STORAGE_KEY = "latte.continue.terminalDirs.v1";

interface ScopeEntry {
  scope: string;
  dirs: string[];
}

function isWindowsDrivePath(path: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(path);
}

function isWindowsUncPath(path: string): boolean {
  return /^\\\\[^\\]+\\[^\\]+/.test(path);
}

function isWindowsTerminalPath(path: string): boolean {
  return isWindowsDrivePath(path) || isWindowsUncPath(path);
}

function stripWindowsVerbatim(path: string): string {
  if (/^\\\\\?\\UNC\\/i.test(path)) {
    return `\\\\${path.slice(8)}`;
  }
  if (path.startsWith("\\\\?\\")) {
    return path.slice(4);
  }
  return path;
}

export function trimTrailingSlash(path: string): string {
  const clean = stripWindowsVerbatim(path);
  if (isWindowsDrivePath(clean)) {
    const normalized = clean.replace(/\//g, "\\");
    return normalized.length > 3 ? normalized.replace(/\\+$/, "") : normalized;
  }
  if (isWindowsUncPath(clean)) {
    return clean.replace(/[\\/]+$/, "");
  }
  return clean.length > 1 ? clean.replace(/\/+$/, "") : clean;
}

export function normalizeTerminalPath(path: string | undefined): string | null {
  if (!path || /[\x00-\x1f\x7f]/.test(path)) return null;
  const trimmed = stripWindowsVerbatim(path.trim());
  if (trimmed.length > 4096) {
    return null;
  }
  if (isWindowsTerminalPath(trimmed)) {
    return trimTrailingSlash(trimmed);
  }
  if (!trimmed.startsWith("/")) {
    return null;
  }
  return trimTrailingSlash(trimmed);
}

export function pathBasename(path: string): string {
  const clean = trimTrailingSlash(path);
  if (clean === "/" || /^[A-Za-z]:\\$/.test(clean)) return clean;
  const idx = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  return idx >= 0 ? clean.slice(idx + 1) : clean;
}

export function formatTerminalDirectorySubtitle(
  projectPath: string | undefined,
  targetPath: string,
): string {
  const cleanTarget = trimTrailingSlash(targetPath);
  if (!projectPath) return cleanTarget;
  const cleanRoot = trimTrailingSlash(projectPath);
  if (isWindowsTerminalPath(cleanTarget) || isWindowsTerminalPath(cleanRoot)) {
    if (cleanTarget.toLowerCase() === cleanRoot.toLowerCase()) {
      return cleanTarget;
    }
    const prefix = cleanRoot.endsWith("\\") ? cleanRoot : `${cleanRoot}\\`;
    if (cleanTarget.toLowerCase().startsWith(prefix.toLowerCase())) {
      const rel = cleanTarget.slice(prefix.length).replace(/\\/g, "/");
      return rel.length > 48 ? `…/${rel.slice(-45)}` : rel;
    }
    return cleanTarget;
  }
  if (cleanTarget === cleanRoot) return cleanRoot;
  if (cleanTarget.startsWith(`${cleanRoot}/`)) {
    const rel = cleanTarget.slice(cleanRoot.length + 1);
    return rel.length > 48 ? `…/${rel.slice(-45)}` : rel;
  }
  return cleanTarget;
}

/**
 * Clear any half-typed prompt characters via Ctrl+E + Ctrl+U and switch into
 * `targetPath` using POSIX single-quote escaping (or PowerShell quoting on
 * Windows hosts).
 */
export function shellCdCommand(
  targetPath: string,
  pathSyntax: PathSyntax,
): string {
  const clean = trimTrailingSlash(targetPath);
  if (pathSyntax === "windows") {
    const escaped = clean.replace(/'/g, "''");
    return `Set-Location -LiteralPath '${escaped}'\r`;
  }
  const escaped = clean.replace(/'/g, "'\\''");
  return `\x05\x15cd -- '${escaped}'\r`;
}

export function shellCdPreviousCommand(): string {
  return "\x05\x15cd -\r";
}

function scopeKey(hostId: string, projectId: string): string {
  return JSON.stringify([hostId, projectId]);
}

function readStore(): ScopeEntry[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const entries: ScopeEntry[] = [];
    for (const item of parsed) {
      if (
        item &&
        typeof item === "object" &&
        typeof (item as ScopeEntry).scope === "string" &&
        Array.isArray((item as ScopeEntry).dirs)
      ) {
        const dirs = (item as ScopeEntry).dirs
          .map((d) => (typeof d === "string" ? normalizeTerminalPath(d) : null))
          .filter((d): d is string => d !== null)
          .slice(0, MAX_STORED_RAW_DIRS);
        if (dirs.length > 0) {
          entries.push({ scope: (item as ScopeEntry).scope, dirs });
        }
      }
      if (entries.length >= MAX_TERMINAL_DIR_SCOPES) break;
    }
    return entries;
  } catch {
    return [];
  }
}

function writeStore(entries: ScopeEntry[]): void {
  try {
    if (entries.length === 0) {
      localStorage.removeItem(STORAGE_KEY);
    } else {
      localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify(entries.slice(0, MAX_TERMINAL_DIR_SCOPES)),
      );
    }
  } catch {
    // Ignore WebView storage quota errors; in-session navigation still functions.
  }
}

export function recordTerminalDirectory(
  hostId: string,
  projectId: string,
  path: string | undefined,
): boolean {
  const normalized = normalizeTerminalPath(path);
  if (!hostId || !projectId || !normalized) return false;
  const key = scopeKey(hostId, projectId);
  const store = readStore();
  const existing = store.find((entry) => entry.scope === key);
  if (existing && existing.dirs[0] === normalized && store[0]?.scope === key) {
    return false;
  }
  const nextDirs = [
    normalized,
    ...(existing?.dirs.filter((d) => d !== normalized) ?? []),
  ].slice(0, MAX_STORED_RAW_DIRS);
  const nextStore: ScopeEntry[] = [
    { scope: key, dirs: nextDirs },
    ...store.filter((entry) => entry.scope !== key),
  ].slice(0, MAX_TERMINAL_DIR_SCOPES);
  writeStore(nextStore);
  return true;
}

export function readTerminalRecentDirectories(
  hostId: string,
  projectId: string,
  excludePaths: readonly (string | undefined)[] = [],
): string[] {
  if (!hostId || !projectId) return [];
  const excluded = new Set(
    excludePaths
      .map((p) => normalizeTerminalPath(p))
      .filter((p): p is string => p !== null),
  );
  const key = scopeKey(hostId, projectId);
  const found = readStore().find((entry) => entry.scope === key);
  if (!found) return [];
  return found.dirs
    .filter((dir) => !excluded.has(dir))
    .slice(0, MAX_TERMINAL_RECENT_DIRS);
}

export function clearTerminalDirectoryHistory(
  hostId: string,
  projectId: string,
): void {
  if (!hostId || !projectId) return;
  const key = scopeKey(hostId, projectId);
  const next = readStore().filter((entry) => entry.scope !== key);
  writeStore(next);
}
