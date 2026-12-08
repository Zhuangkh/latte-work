import { expect, test } from "@playwright/test";
import { MockWorkbenchHost } from "./mockTauri";

test.describe("Continue web-ui appearance, ambient motion, and storage upgrade", () => {
  test("migrates legacy latte-work.* appearance and motion keys on startup and persists updates across reload", async ({
    page,
  }) => {
    const host = new MockWorkbenchHost();
    await host.install(page);

    // Seed pre-rename localStorage once before the very first mount (never on reload).
    await page.addInitScript(() => {
      if (sessionStorage.getItem("__seeded_legacy_storage") === "1") return;
      sessionStorage.setItem("__seeded_legacy_storage", "1");
      localStorage.setItem(
        "latte-work.appearance.v1",
        JSON.stringify({
          version: 1,
          mode: "dark",
          light: {
            accent: "#2B5CD9",
            background: "#F8F7F4",
            foreground: "#181816",
            contrast: 50,
            translucentSidebar: false,
            uiFont: "system",
            contentFont: "inherit",
            codeFont: "system",
            uiWeight: "400",
            contentWeight: "400",
            codeWeight: "400",
          },
          dark: {
            accent: "#7CA6F2",
            background: "#161514",
            foreground: "#F2F0EC",
            contrast: 50,
            translucentSidebar: false,
            uiFont: "system",
            contentFont: "inherit",
            codeFont: "system",
            uiWeight: "400",
            contentWeight: "400",
            codeWeight: "400",
          },
        }),
      );
      localStorage.setItem("latte-work.appearance.migrated-v1", "1");
      localStorage.setItem(
        "latte-work.ambient-motion.v2",
        JSON.stringify({ enabled: false, style: "aurora-veil" }),
      );
    });

    await page.goto("/");
    await expect(
      page.getByText("continue", { exact: true }).first(),
    ).toBeVisible();

    // Startup migration preserves dark polarity and disabled motion while cleaning legacy keys.
    await expect
      .poll(() => page.evaluate(() => document.documentElement.dataset.theme))
      .toBe("dark");
    const migrated = await page.evaluate(() => ({
      legacyAppearance: localStorage.getItem("latte-work.appearance.v1"),
      legacyMotion: localStorage.getItem("latte-work.ambient-motion.v2"),
      currentMotion: localStorage.getItem("continue.ambient-motion.v2"),
    }));
    expect(migrated.legacyAppearance).toBeNull();
    expect(migrated.legacyMotion).toBeNull();
    expect(JSON.parse(migrated.currentMotion ?? "{}")).toEqual({
      enabled: false,
      style: "aurora-veil",
    });

    // Open Settings -> Appearance, verify preserved state, then toggle motion ON and switch to Light.
    await page.getByRole("button", { name: "设置" }).click();
    await page.getByRole("tab", { name: "外观" }).click();

    const motionSwitch = page.getByRole("switch", { name: "界面动效" });
    await expect(motionSwitch).toHaveAttribute("aria-checked", "false");
    await motionSwitch.click();
    await expect(motionSwitch).toHaveAttribute("aria-checked", "true");

    await page.getByRole("button", { name: "浅色", exact: true }).click();
    await expect
      .poll(() => page.evaluate(() => document.documentElement.dataset.theme))
      .toBe("light");

    // Reloading must preserve both the light polarity and the re-enabled aurora-veil style.
    await page.reload();
    await expect
      .poll(() => page.evaluate(() => document.documentElement.dataset.theme))
      .toBe("light");
    const persisted = await page.evaluate(() =>
      JSON.parse(localStorage.getItem("continue.ambient-motion.v2") ?? "{}"),
    );
    expect(persisted).toEqual({ enabled: true, style: "aurora-veil" });
  });
});
