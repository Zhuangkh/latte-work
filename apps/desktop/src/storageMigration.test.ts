// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { defaultAppearance, readAppearance } from "./appearance";
import {
  clearBrowserHistory,
  readBrowserHistory,
  removeBrowserVisit,
} from "./browserHistory";
import { readLinkTarget } from "./browserLinks";
import { readCatalog } from "./projectCatalog";
import { readPinnedCache } from "./sessionNavigation";
import { migrateLegacyStorage, readStorageItem } from "./storageMigration";
import { readAmbientMotion } from "./welcomeSnowStore";

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
});

it("migrates static and dynamic latte-work.* keys without overwriting newer continue.* keys", () => {
  localStorage.setItem("latte-work.link-target.v1", "system");
  localStorage.setItem(
    "latte-work.browser-history.v1",
    JSON.stringify([
      {
        id: "v1",
        url: "https://example.com/",
        title: "Example",
        at: 1700000000000,
      },
    ]),
  );
  localStorage.setItem(
    'latte-work.agent-selection.v1:["local","claude"]',
    JSON.stringify({ model: "claude-opus-4-6", effort: "high" }),
  );
  localStorage.setItem(
    "latte-work.ambient-motion.v2",
    JSON.stringify({ enabled: false, style: "aurora-veil" }),
  );
  localStorage.setItem("latte-work.unregistered-future.v1", "keep-untouched");
  localStorage.setItem(
    "latte-work.sidebar.v1",
    JSON.stringify({ open: false }),
  );
  localStorage.setItem("continue.sidebar.v1", JSON.stringify({ open: true }));

  migrateLegacyStorage();

  expect(localStorage.getItem("continue.link-target.v1")).toBe("system");
  expect(localStorage.getItem("latte-work.link-target.v1")).toBeNull();
  expect(readBrowserHistory()).toHaveLength(1);
  expect(readBrowserHistory()[0]?.url).toBe("https://example.com/");
  expect(
    localStorage.getItem('continue.agent-selection.v1:["local","claude"]'),
  ).toContain("claude-opus-4-6");
  expect(readAmbientMotion()).toEqual({ enabled: false, style: "aurora-veil" });
  expect(localStorage.getItem("continue.ambient-motion.v2")).toBe(
    JSON.stringify({ enabled: false, style: "aurora-veil" }),
  );
  expect(localStorage.getItem("latte-work.ambient-motion.v2")).toBeNull();
  // Unrecognized latte-work.* keys are never moved or deleted by startup migration.
  expect(localStorage.getItem("latte-work.unregistered-future.v1")).toBe(
    "keep-untouched",
  );
  expect(localStorage.getItem("continue.unregistered-future.v1")).toBeNull();
  // Existing continue.* value takes precedence and cleans up stale legacy key.
  expect(localStorage.getItem("continue.sidebar.v1")).toBe(
    JSON.stringify({ open: true }),
  );
  expect(localStorage.getItem("latte-work.sidebar.v1")).toBeNull();
});

it("preserves legacy preferences and history even when storage quota blocks migration writes", () => {
  const visits = [
    {
      id: "v-legacy",
      url: "https://docs.example.test/guide",
      title: "Guide",
      at: 1700000000001,
    },
  ];
  localStorage.setItem("latte-work.browser-history.v1", JSON.stringify(visits));
  localStorage.setItem("latte-work.link-target.v1", "system");
  localStorage.setItem(
    "latte-work.projects.v1",
    JSON.stringify({ local: [{ id: "p1", name: "Demo", path: "/demo" }] }),
  );
  localStorage.setItem("latte-work.pinned-sessions.v1", JSON.stringify({}));
  localStorage.setItem(
    "latte-work.appearance.v1",
    JSON.stringify({
      ...defaultAppearance(),
      mode: "dark",
    }),
  );
  localStorage.setItem(
    "latte-work.ambient-motion.v2",
    JSON.stringify({ enabled: false, style: "gentle-rain" }),
  );

  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("QuotaExceededError");
  });

  migrateLegacyStorage();
  expect(localStorage.getItem("latte-work.browser-history.v1")).not.toBeNull();
  expect(readStorageItem("continue.link-target.v1")).toBe("system");
  expect(readLinkTarget()).toBe("system");
  expect(readBrowserHistory()).toEqual(visits);
  expect(readCatalog()).toEqual({
    local: [{ id: "p1", name: "Demo", path: "/demo" }],
  });
  expect(readPinnedCache()).toEqual({});
  const loadedAppearance = readAppearance();
  expect(loadedAppearance.error).toBe("");
  expect(loadedAppearance.settings.mode).toBe("dark");
  expect(readAmbientMotion()).toEqual({ enabled: false, style: "gentle-rain" });

  // Even while quota still rejects every setItem write, clearing or deleting the
  // final legacy-only browser history entry must still succeed and free the legacy key.
  clearBrowserHistory();
  expect(readBrowserHistory()).toEqual([]);
  expect(localStorage.getItem("latte-work.browser-history.v1")).toBeNull();
});

it("deletes individual and all upgraded browser visits under a byte-capped full quota", () => {
  const visits = [
    {
      id: "v1",
      url: "https://docs.example.test/one",
      title: "Page One",
      at: 1700000000001,
    },
    {
      id: "v2",
      url: "https://docs.example.test/two",
      title: "Page Two",
      at: 1700000000002,
    },
  ];
  const legacyKey = "latte-work.browser-history.v1";
  const legacyPayload = JSON.stringify(visits);
  localStorage.setItem(legacyKey, legacyPayload);

  // Enforce a hard byte cap equal to the currently stored legacy entry (0 free bytes).
  const totalBytes = () => {
    let bytes = 0;
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i)!;
      bytes += k.length + (localStorage.getItem(k)?.length ?? 0);
    }
    return bytes;
  };
  const cap = totalBytes();
  const realSetItem = Storage.prototype.setItem;
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k: string,
    v: string,
  ) {
    const existing = this.getItem(k);
    const delta =
      existing === null ? k.length + v.length : v.length - existing.length;
    if (totalBytes() + delta > cap) {
      throw new DOMException("QuotaExceededError", "QuotaExceededError");
    }
    return realSetItem.call(this, k, v);
  });

  // Startup migration cannot duplicate the entry under 0 free bytes.
  migrateLegacyStorage();
  expect(localStorage.getItem(legacyKey)).toBe(legacyPayload);
  expect(localStorage.getItem("continue.browser-history.v1")).toBeNull();

  // Deleting one visit must free the legacy copy and persist the remaining visit.
  removeBrowserVisit("v1");
  expect(localStorage.getItem(legacyKey)).toBeNull();
  expect(readBrowserHistory()).toEqual([visits[1]]);

  // Clearing the remaining visit also succeeds under the same cap.
  clearBrowserHistory();
  expect(readBrowserHistory()).toEqual([]);
});
