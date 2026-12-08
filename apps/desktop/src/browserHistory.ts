import { useEffect, useState } from "react";
import { webLink } from "./browserLinks";
import {
  legacyStorageKey,
  readStorageItem,
  removeLegacyStorageItem,
  writeStorageItem,
} from "./storageMigration";
export type BrowserVisit = {
  id: string;
  url: string;
  title: string;
  at: number;
};
const key = "continue.browser-history.v1";
const changed = "continue-browser-history";
const limit = 500;
export function readBrowserHistory(): BrowserVisit[] {
  const raw = readStorageItem(key);
  if (!raw) return [];
  if (raw.length > 5 * 1024 * 1024) throw new Error("浏览记录过大");
  const value: unknown = JSON.parse(raw);
  if (!Array.isArray(value)) throw new Error("浏览记录无效");
  return value
    .slice(-limit)
    .filter(
      (item): item is BrowserVisit =>
        !!item &&
        typeof item.id === "string" &&
        typeof item.url === "string" &&
        !!webLink(item.url) &&
        typeof item.title === "string" &&
        item.title.length <= 256 &&
        typeof item.at === "number" &&
        Number.isFinite(item.at),
    );
}
function save(items: BrowserVisit[]) {
  const next = items.slice(-limit);
  const serialized = JSON.stringify(next);
  try {
    writeStorageItem(key, serialized);
  } catch (error) {
    // Clearing or removing the final legacy-only visit still succeeds when
    // quota prevents writing "[]" because absent keys represent an empty list.
    if (next.length === 0 && localStorage.getItem(key) === null) {
      removeLegacyStorageItem(key);
      if (readStorageItem(key) === null) {
        window.dispatchEvent(new Event(changed));
        return;
      }
    }
    throw error;
  }
  window.dispatchEvent(new Event(changed));
}
export function recordBrowserVisit(url: string, title?: string) {
  const address = webLink(url);
  if (!address) return;
  const items = readBrowserHistory();
  const latest = items.at(-1);
  const label = (
    title ||
    (latest?.url === address && latest.title) ||
    new URL(address).hostname
  ).slice(0, 256);
  if (latest?.url === address) latest.title = label;
  else
    items.push({
      id: crypto.randomUUID(),
      url: address,
      title: label,
      at: Date.now(),
    });
  save(items);
}
export function updateBrowserVisitTitle(url: string, title: string) {
  const address = webLink(url);
  if (!address) return;
  const items = readBrowserHistory();
  const item = [...items].reverse().find((item) => item.url === address);
  if (!item || item.title === title) return;
  item.title = title.slice(0, 256);
  save(items);
}
export function removeBrowserVisit(id: string) {
  save(readBrowserHistory().filter((item) => item.id !== id));
}
export function clearBrowserHistory() {
  save([]);
}
export function useBrowserHistory(
  report: (error: unknown) => void,
  active = true,
) {
  const [items, setItems] = useState<BrowserVisit[]>([]);
  useEffect(() => {
    if (!active) return;
    const reload = () => {
      try {
        setItems(readBrowserHistory());
      } catch (error) {
        report(error);
      }
    };
    reload();
    const storage = (event: StorageEvent) => {
      if (event.key === key || event.key === legacyStorageKey(key)) reload();
    };
    window.addEventListener(changed, reload);
    window.addEventListener("storage", storage);
    return () => {
      window.removeEventListener(changed, reload);
      window.removeEventListener("storage", storage);
    };
  }, [report, active]);
  return items;
}
