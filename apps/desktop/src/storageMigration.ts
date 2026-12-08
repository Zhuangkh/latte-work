const LEGACY_PREFIX = "latte-work.";
const CURRENT_PREFIX = "continue.";

/**
 * Explicit allowlist of renamed `latte-work.*` storage entries so startup
 * migration never moves or deletes unrecognized legacy keys.
 */
const MIGRATED_STATIC_SUFFIXES = new Set([
  "ambient-motion.v2",
  "appearance.editorial-v2",
  "appearance.migrated-v1",
  "appearance.migrated-v2",
  "appearance.migrated-v3",
  "appearance.v1",
  "browser-history.v1",
  "file-tree-width.v1",
  "file-wrap.v1",
  "link-target.v1",
  "pinned-order.v1",
  "pinned-sessions.v1",
  "project-expansion.v1",
  "project-order.v1",
  "projects.v1",
  "sidebar-sections.v1",
  "sidebar.v1",
  "welcome-effect.v1",
  "welcome-snow.v1",
]);

const MIGRATED_DYNAMIC_PREFIXES = [
  "agent-selection.v1:",
  "conversation-workspace.v1:",
];

function isMigratedLegacyKey(key: string): boolean {
  if (!key.startsWith(LEGACY_PREFIX)) return false;
  const suffix = key.slice(LEGACY_PREFIX.length);
  return (
    MIGRATED_STATIC_SUFFIXES.has(suffix) ||
    MIGRATED_DYNAMIC_PREFIXES.some((prefix) => suffix.startsWith(prefix))
  );
}

export function legacyStorageKey(key: string): string | null {
  return key.startsWith(CURRENT_PREFIX)
    ? LEGACY_PREFIX + key.slice(CURRENT_PREFIX.length)
    : null;
}

/**
 * Read a `continue.*` localStorage entry, falling back to its pre-rename
 * `latte-work.*` key when upgrading (including if storage quota prevented
 * eager copy-migration at startup).
 */
export function readStorageItem(
  key: string,
  storage: Storage = localStorage,
): string | null {
  const value = storage.getItem(key);
  if (value !== null) return value;
  const legacy = legacyStorageKey(key);
  return legacy ? storage.getItem(legacy) : null;
}

export function removeLegacyStorageItem(
  key: string,
  storage: Storage = localStorage,
): void {
  const legacy = legacyStorageKey(key);
  if (!legacy) return;
  try {
    storage.removeItem(legacy);
  } catch {
    /* Nonessential cleanup when storage is unavailable. */
  }
}

/**
 * Write a `continue.*` localStorage entry and clean up its pre-rename
 * `latte-work.*` key. When storage quota is full while only the legacy key
 * exists, frees the legacy key before retrying so shrinking or clearing an
 * upgraded entry does not require 2x quota, restoring the legacy entry if the
 * retry still fails.
 */
export function writeStorageItem(
  key: string,
  value: string,
  storage: Storage = localStorage,
): void {
  try {
    storage.setItem(key, value);
    removeLegacyStorageItem(key, storage);
    return;
  } catch (error) {
    const legacy = legacyStorageKey(key);
    if (!legacy) throw error;
    const legacyValue = storage.getItem(legacy);
    if (legacyValue === null) throw error;
    const hadCurrent = storage.getItem(key) !== null;
    storage.removeItem(legacy);
    try {
      storage.setItem(key, value);
    } catch (retryError) {
      if (!hadCurrent) {
        try {
          storage.setItem(legacy, legacyValue);
        } catch {
          /* Best-effort rollback when storage rejects all writes. */
        }
      }
      throw retryError;
    }
  }
}

/**
 * Copy known pre-rename `latte-work.*` entries to `continue.*` on startup
 * without overwriting newer values. Old keys are removed only after the new
 * key persists.
 */
export function migrateLegacyStorage(storage: Storage = localStorage): void {
  try {
    const legacyKeys: string[] = [];
    for (let i = 0; i < storage.length; i++) {
      const key = storage.key(i);
      if (key && isMigratedLegacyKey(key)) legacyKeys.push(key);
    }
    for (const oldKey of legacyKeys) {
      const nextKey = CURRENT_PREFIX + oldKey.slice(LEGACY_PREFIX.length);
      if (storage.getItem(nextKey) !== null) {
        storage.removeItem(oldKey);
        continue;
      }
      const value = storage.getItem(oldKey);
      if (value === null) continue;
      try {
        storage.setItem(nextKey, value);
        storage.removeItem(oldKey);
      } catch {
        /* Keep the legacy key intact when storage quota is full. */
      }
    }
  } catch {
    /* Storage may be unavailable in restricted contexts. */
  }
}
