// @vitest-environment jsdom
/// <reference types="vite/client" />
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import exampleTheme from "../../../docs/themes/latte-default.json";
import tokensCss from "./tokens.css?inline";
import { AppearanceProvider } from "./AppearanceProvider";
import { AppearanceSettings } from "./AppearanceSettings";
import {
  APPEARANCE_KEY,
  applyAppearance,
  contrastRatio,
  defaultAppearance,
  minimumThemeContrast,
  parseAppearance,
  presets,
  readAppearance,
  resolveTheme,
  saveAppearance,
  themeTokens,
} from "./appearance";
let media: {
  matches: boolean;
  addEventListener: ReturnType<typeof vi.fn>;
  removeEventListener: ReturnType<typeof vi.fn>;
};
beforeEach(() => {
  localStorage.clear();
  media = {
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  };
  vi.stubGlobal("matchMedia", () => media);
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.documentElement.removeAttribute("style");
  delete (document as Partial<Document>).execCommand;
  Reflect.deleteProperty(navigator, "clipboard");
});
it("round-trips both palettes and font preferences through durable storage", () => {
  const settings = defaultAppearance();
  settings.mode = "light";
  settings.dark.uiFont = "serif";
  settings.light.contrast = 80;
  expect(saveAppearance(settings)).toBe("");
  expect(readAppearance().settings).toEqual(settings);
  expect(parseAppearance(JSON.stringify(settings))).toEqual(settings);
});
it("falls back on corrupt or future storage without overwriting the original", () => {
  localStorage.setItem(APPEARANCE_KEY, '{"version":2}');
  expect(readAppearance().error).not.toBe("");
  expect(readAppearance().settings).toEqual(defaultAppearance());
  expect(localStorage.getItem(APPEARANCE_KEY)).toBe('{"version":2}');
});
it("reports storage failure while leaving the requested appearance usable", () => {
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("quota");
  });
  expect(saveAppearance(defaultAppearance())).toContain("无法保存");
});
it.each([
  ["background", "url(https://example.com)"],
  ["accent", "#123"],
  ["contrast", 101],
  ["contrast", null],
  ["uiFont", "__proto__"],
  ["uiFont", ["system"]],
  ["codeWeight", "900"],
  ["translucentSidebar", "false"],
])("rejects malformed imported %s atomically", (key, value) => {
  const settings = defaultAppearance();
  const input = { ...settings, dark: { ...settings.dark, [key]: value } };
  expect(() => parseAppearance(JSON.stringify(input))).toThrow();
  expect(readAppearance().settings).toEqual(settings);
});
it("bounds imports and strips unexpected fields", () => {
  expect(() => parseAppearance(" ".repeat(32769))).toThrow("32 KB");
  const settings = defaultAppearance();
  const parsed = parseAppearance(
    JSON.stringify({
      ...settings,
      dark: { ...settings.dark, css: "injected" },
    }),
  );
  expect(parsed).toEqual(settings);
});
it("resolves system and explicit modes independently and derives valid colors", () => {
  expect(resolveTheme("system", true)).toBe("dark");
  expect(resolveTheme("system", false)).toBe("light");
  expect(resolveTheme("light", true)).toBe("light");
  expect(resolveTheme("dark", false)).toBe("dark");
  for (const kind of ["light", "dark"] as const) {
    const theme = defaultAppearance()[kind];
    const tokens = themeTokens(theme);
    expect(contrastRatio(theme.background, theme.foreground)).toBeGreaterThan(
      10,
    );
    expect(
      contrastRatio(tokens["--color-primary"], tokens["--color-on-primary"]),
    ).toBeGreaterThan(4.5);
    for (const [key, value] of Object.entries(tokens))
      if (key.startsWith("--color"))
        expect(value).toMatch(/^#[\da-f]{6}([\da-f]{2})?$/i);
  }
});
it("updates live on system changes and removes its subscription on unmount", () => {
  const view = render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  expect(document.documentElement.dataset.theme).toBe("dark");
  const listener = media.addEventListener.mock.calls[0][1];
  act(() => {
    media.matches = false;
    listener();
  });
  expect(document.documentElement.dataset.theme).toBe("light");
  fireEvent.click(screen.getByRole("button", { name: "深色" }));
  act(() => {
    media.matches = false;
    listener();
  });
  expect(document.documentElement.dataset.theme).toBe("dark");
  view.unmount();
  expect(media.removeEventListener).toHaveBeenCalledWith("change", listener);
});
it("edits, persists, restores and resets only the selected palette", () => {
  const view = render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  fireEvent.change(screen.getByRole("textbox", { name: "强调色" }), {
    target: { value: "#FF0000" },
  });
  expect(
    document.documentElement.style.getPropertyValue("--color-primary"),
  ).toBe("#FF0000");
  expect(
    document.documentElement.style.getPropertyValue("--shadow-composer-focus"),
  ).toContain("0 0 0 1.5px #FF000012");
  fireEvent.click(screen.getByRole("switch", { name: "半透明侧边栏" }));
  expect(
    document.documentElement.style.getPropertyValue("--color-sidebar"),
  ).toMatch(/c7$/);
  view.unmount();
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  expect(
    (
      screen.getByRole("textbox", {
        name: "强调色",
      }) as HTMLInputElement
    ).value,
  ).toBe("#FF0000");
  fireEvent.click(screen.getByRole("button", { name: "浅色" }));
  fireEvent.change(screen.getByRole("textbox", { name: "强调色" }), {
    target: { value: "#336699" },
  });
  fireEvent.click(screen.getByRole("button", { name: "恢复此主题默认值" }));
  expect(readAppearance().settings.dark.accent).toBe("#FF0000");
  expect(readAppearance().settings.light).toEqual(defaultAppearance().light);
});
it("shows invalid color and import feedback without applying invalid values", async () => {
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  fireEvent.change(screen.getByRole("textbox", { name: "背景" }), {
    target: { value: "#xx" },
  });
  expect(screen.getByText("请输入 #RRGGBB")).toBeTruthy();
  expect(
    document.documentElement.style.getPropertyValue("--color-canvas"),
  ).toBe(defaultAppearance().dark.background);
  fireEvent.click(screen.getByRole("button", { name: "导入" }));
  const input = screen.getByLabelText("导入主题 JSON 文件");
  await act(async () =>
    fireEvent.change(input, {
      target: { files: [{ size: 2, text: async () => "{}" }] },
    }),
  );
  expect(screen.getByRole("alert").textContent).toContain("不支持");
  expect(localStorage.getItem(APPEARANCE_KEY)).toBeNull();
  const imported = defaultAppearance();
  imported.mode = "light";
  await act(async () =>
    fireEvent.change(input, {
      target: {
        files: [{ size: 1000, text: async () => JSON.stringify(imported) }],
      },
    }),
  );
  expect(document.documentElement.dataset.theme).toBe("light");
  expect(readAppearance().settings).toEqual(imported);
});
it("uses user fonts across UI, content and code", () => {
  const settings = defaultAppearance();
  settings.dark.uiFont = "serif";
  settings.dark.contentFont = "inherit";
  settings.dark.codeFont = "menlo";
  applyAppearance(settings, true);
  const css = document.documentElement.style;
  expect(css.getPropertyValue("--font-ui")).toContain("Georgia");
  expect(css.getPropertyValue("--font-content")).toBe(
    css.getPropertyValue("--font-ui"),
  );
  expect(css.getPropertyValue("--font-code")).toContain("Menlo");
});

it("migrates untouched legacy Latte palettes while preserving explicit serif choices and imported themes", async () => {
  // Baseline 0271acf user who explicitly selected contentFont: "serif" must NEVER have their serif preference wiped on upgrade.
  const baselineUserSerif = defaultAppearance();
  baselineUserSerif.mode = "dark";
  baselineUserSerif.dark = {
    ...baselineUserSerif.dark,
    accent: "#F2F2F2",
    background: "#181818",
    foreground: "#F2F2F2",
    contentFont: "serif",
    uiWeight: "400",
    translucentSidebar: true,
  };
  baselineUserSerif.light = {
    ...baselineUserSerif.light,
    accent: "#2563EB",
    background: "#FFFFFF",
    foreground: "#181818",
    contentFont: "serif",
    uiWeight: "400",
    contrast: 75,
  };
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(baselineUserSerif));

  const migrated = readAppearance().settings;
  expect(migrated.mode).toBe("dark");
  expect(migrated.dark).toEqual({
    ...baselineUserSerif.dark,
    ...presets.dark.Continue,
    contentFont: "serif",
    uiWeight: "500",
  });
  expect(migrated.light).toEqual({
    ...baselineUserSerif.light,
    ...presets.light.Continue,
    contentFont: "serif",
    uiWeight: "500",
  });

  // Interim editorial-v2 dev sessions reset default serif back to inherit once.
  localStorage.setItem("latte-work.appearance.editorial-v2", "1");
  const fromInterim = readAppearance().settings;
  expect(fromInterim.dark.contentFont).toBe("inherit");
  expect(fromInterim.light.contentFont).toBe("inherit");
  expect(themeTokens(fromInterim.dark)["--font-ui"]).toContain("-apple-system");
  expect(themeTokens(fromInterim.dark)["--font-ui"]).toContain(
    "Inter Variable",
  );
  expect(themeTokens(fromInterim.dark)["--font-content"]).toBe(
    themeTokens(fromInterim.dark)["--font-ui"],
  );
  expect(themeTokens(fromInterim.dark)["--font-code"]).toContain(
    "ui-monospace",
  );
  expect(themeTokens(fromInterim.dark)["--font-code"]).toContain(
    "JetBrains Mono Variable",
  );
  expect(themeTokens(fromInterim.dark)["--font-code"]).toContain("PingFang SC");

  // Previous interim amber and Warm Obsidian Latte/Continue defaults migrate cleanly to Crisp Obsidian / Pure Daylight,
  // and PR #50 drifted third-party presets migrate once to their official upstream triples.
  localStorage.removeItem("latte-work.appearance.editorial-v2");
  const interim = defaultAppearance();
  interim.dark = {
    ...interim.dark,
    accent: "#7CA6F2",
    background: "#161514",
    foreground: "#F2F0EC",
  };
  interim.light = {
    ...interim.light,
    accent: "#5C6BC0",
    background: "#EFF1F5",
    foreground: "#1E2030",
  };
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(interim));
  expect(readAppearance().settings.dark).toMatchObject(presets.dark.Continue);
  expect(readAppearance().settings.light).toMatchObject(
    presets.light.Catppuccin,
  );
  expect(
    themeTokens(defaultAppearance().dark)["--shadow-composer-focus"],
  ).toContain("0 0 0 1.5px #6EA1F712");
  expect(
    themeTokens(defaultAppearance().light)["--shadow-composer-focus"],
  ).toContain("0 0 0 1.5px #2563EB10");

  // Manually importing a theme JSON (even containing legacy Latte colors or uiWeight "400") must NOT be re-migrated.
  localStorage.clear();
  const view = render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const importedLegacy = {
    version: 1 as const,
    mode: "dark" as const,
    dark: {
      ...defaultAppearance().dark,
      accent: "#F2F2F2",
      background: "#181818",
      foreground: "#F2F2F2",
      contentFont: "serif" as const,
      uiWeight: "400" as const,
    },
    light: {
      ...defaultAppearance().light,
      accent: "#2563EB",
      background: "#FFFFFF",
      foreground: "#181818",
      uiWeight: "400" as const,
    },
  };
  const input = screen.getByLabelText("导入主题 JSON 文件");
  await act(async () =>
    fireEvent.change(input, {
      target: {
        files: [
          { size: 512, text: async () => JSON.stringify(importedLegacy) },
        ],
      },
    }),
  );
  expect(
    document.documentElement.style.getPropertyValue("--color-canvas"),
  ).toBe("#181818");
  expect(
    document.documentElement.style.getPropertyValue("--color-primary"),
  ).toBe("#F2F2F2");
  expect(document.documentElement.style.getPropertyValue("--weight-ui")).toBe(
    "400",
  );
  expect(readAppearance().settings).toEqual(importedLegacy);
  view.unmount();
});

it("preserves user-saved uiWeight 400 and imported historical palettes when upgrading from main (migrated-v1)", () => {
  // 1. User saved custom theme + explicit uiWeight "400" on main (`migrated-v1`).
  const savedOnMainCustom = {
    ...defaultAppearance(),
    light: {
      ...defaultAppearance().light,
      accent: "#1D4ED8",
      background: "#FAFAFA",
      foreground: "#111827",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
    dark: {
      ...defaultAppearance().dark,
      accent: "#60A5FA",
      background: "#0F172A",
      foreground: "#F1F5F9",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
  };
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(savedOnMainCustom));
  localStorage.setItem("latte-work.appearance.migrated-v1", "1");
  expect(readAppearance().settings).toEqual(savedOnMainCustom);

  // 2. User imported and saved historical v0 Latte palette on main (`migrated-v1`).
  const savedOnMainHistorical = {
    version: 1 as const,
    mode: "dark" as const,
    dark: {
      ...defaultAppearance().dark,
      accent: "#F2F2F2",
      background: "#181818",
      foreground: "#F2F2F2",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
    light: {
      ...defaultAppearance().light,
      accent: "#2563EB",
      background: "#FFFFFF",
      foreground: "#181818",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
  };
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(savedOnMainHistorical));
  localStorage.setItem("latte-work.appearance.migrated-v1", "1");
  expect(readAppearance().settings).toEqual(savedOnMainHistorical);

  // 3. User kept main's built-in preset colors (`v1`) but explicitly saved uiWeight "400" on main (`migrated-v1`).
  const savedOnMainPresetWith400 = {
    ...defaultAppearance(),
    dark: {
      ...defaultAppearance().dark,
      accent: "#7CA6F2",
      background: "#161514",
      foreground: "#F2F0EC",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
    light: {
      ...defaultAppearance().light,
      accent: "#5C6BC0",
      background: "#EFF1F5",
      foreground: "#1E2030",
      uiFont: "system" as const,
      uiWeight: "400" as const,
    },
  };
  localStorage.setItem(
    APPEARANCE_KEY,
    JSON.stringify(savedOnMainPresetWith400),
  );
  localStorage.setItem("latte-work.appearance.migrated-v1", "1");
  const upgraded = readAppearance().settings;
  expect(upgraded.dark).toMatchObject({
    ...presets.dark.Continue,
    uiWeight: "400",
  });
  expect(upgraded.light).toMatchObject({
    ...presets.light.Catppuccin,
    uiWeight: "400",
  });
});

it("keeps default text and actions readable with clear editorial hierarchy across every surface in both modes", () => {
  expect(Object.keys(presets.dark)).toEqual([
    "Continue",
    "Material",
    "GitHub",
    "One",
    "Tokyo Night",
    "Catppuccin",
    "Nord",
    "Rosé Pine",
    "Ayu",
    "Solarized",
    "Everforest",
    "Gruvbox",
  ]);
  expect(Object.keys(presets.dark)).toHaveLength(12);
  expect(Object.keys(presets.light)).toEqual(Object.keys(presets.dark));
  expect(presets.dark.Continue).toEqual({
    accent: "#6EA1F7",
    background: "#121316",
    foreground: "#F3F4F6",
  });
  expect(presets.light.Continue).toEqual({
    accent: "#2563EB",
    background: "#FFFFFF",
    foreground: "#15171A",
  });

  // Official third-party core triples match upstream specifications without synthetic bleaching or cross-polarity swaps.
  expect(presets.dark.Material).toEqual({
    accent: "#82AAFF",
    background: "#263238",
    foreground: "#EEFFFF",
  });
  expect(presets.light.Material).toEqual({
    accent: "#2962FF",
    background: "#FAFAFA",
    foreground: "#546E7A",
  });
  expect(presets.dark.GitHub).toEqual({
    accent: "#2F81F7",
    background: "#0D1117",
    foreground: "#E6EDF3",
  });
  expect(presets.light.GitHub).toEqual({
    accent: "#0969DA",
    background: "#FFFFFF",
    foreground: "#1F2328",
  });
  expect(presets.dark.Ayu).toEqual({
    accent: "#E6B450",
    background: "#0F1419",
    foreground: "#BFBDB6",
  });
  expect(presets.light.Ayu).toEqual({
    accent: "#FF9940",
    background: "#FCFCFC",
    foreground: "#5C6166",
  });
  expect(presets.dark.Catppuccin).toEqual({
    accent: "#CBA6F7",
    background: "#1E1E2E",
    foreground: "#CDD6F4",
  });
  expect(presets.light.Catppuccin).toEqual({
    accent: "#8839EF",
    background: "#EFF1F5",
    foreground: "#4C4F69",
  });
  expect(presets.dark["Tokyo Night"]).toEqual({
    accent: "#7AA2F7",
    background: "#1A1B26",
    foreground: "#C0CAF5",
  });
  expect(presets.light["Tokyo Night"]).toEqual({
    accent: "#2E7DE9",
    background: "#E1E2E7",
    foreground: "#343B58",
  });
  expect(presets.dark.One).toEqual({
    accent: "#528BFF",
    background: "#282C34",
    foreground: "#ABB2BF",
  });
  expect(presets.light.One).toEqual({
    accent: "#526FFF",
    background: "#FAFAFA",
    foreground: "#383A42",
  });
  expect(presets.dark.Nord).toEqual({
    accent: "#88C0D0",
    background: "#2E3440",
    foreground: "#ECEFF4",
  });
  expect(presets.light.Nord).toEqual({
    accent: "#5E81AC",
    background: "#ECEFF4",
    foreground: "#2E3440",
  });
  expect(presets.dark["Rosé Pine"]).toEqual({
    accent: "#EBBCBA",
    background: "#191724",
    foreground: "#E0DEF4",
  });
  expect(presets.light["Rosé Pine"]).toEqual({
    accent: "#D7827E",
    background: "#FAF4ED",
    foreground: "#575279",
  });
  expect(presets.dark.Solarized).toEqual({
    accent: "#268BD2",
    background: "#002B36",
    foreground: "#93A1A1",
  });
  expect(presets.light.Solarized).toEqual({
    accent: "#268BD2",
    background: "#FDF6E3",
    foreground: "#586E75",
  });
  expect(presets.dark.Everforest).toEqual({
    accent: "#A7C080",
    background: "#2D353B",
    foreground: "#D3C6AA",
  });
  expect(presets.light.Everforest).toEqual({
    accent: "#8DA101",
    background: "#FDF6E3",
    foreground: "#5C6A72",
  });
  expect(presets.dark.Gruvbox).toEqual({
    accent: "#FABD2F",
    background: "#282828",
    foreground: "#EBDBB2",
  });
  expect(presets.light.Gruvbox).toEqual({
    accent: "#B57614",
    background: "#FBF1C7",
    foreground: "#3C3836",
  });

  for (const kind of ["light", "dark"] as const) {
    const tokens = themeTokens(defaultAppearance()[kind]);
    const canvas = tokens["--color-canvas"];
    const rStrong = contrastRatio(tokens["--color-text-strong"], canvas);
    const rPrimary = contrastRatio(tokens["--color-text"], canvas);
    const rSecondary = contrastRatio(tokens["--color-text-secondary"], canvas);
    const rMuted = contrastRatio(tokens["--color-text-muted"], canvas);
    const rFaint = contrastRatio(tokens["--color-text-faint"], canvas);

    expect(tokens["--weight-content-emphasis"]).toBe("600");
    expect(rStrong).toBeGreaterThan(rPrimary);
    // Secondary text stays bright and comfortable to read (>= 9.5:1) while preserving clear hierarchy above muted metadata.
    expect(rPrimary - rSecondary).toBeGreaterThan(4.5);
    expect(rSecondary).toBeGreaterThanOrEqual(9.5);
    expect(rSecondary - rMuted).toBeGreaterThan(3.5);
    expect(rMuted).toBeGreaterThanOrEqual(4.8);
    expect(rFaint).toBeLessThan(rMuted);

    // Inline code pills remain crisp and readable over both canvas and cards.
    expect(
      contrastRatio(
        tokens["--color-code-inline-fg"],
        tokens["--color-code-inline-bg"],
      ),
    ).toBeGreaterThanOrEqual(4.6);

    for (const surface of [
      "canvas",
      "sidebar",
      "surface",
      "elevated",
      "input",
      "composer",
    ]) {
      const background = tokens[`--color-${surface}`];
      // Default Crisp Obsidian / Pure Daylight surfaces carry a clean cool-slate undertone (B >= G >= R, zero muddy yellow cast).
      const r = parseInt(background.slice(1, 3), 16);
      const g = parseInt(background.slice(3, 5), 16);
      const b = parseInt(background.slice(5, 7), 16);
      expect(b).toBeGreaterThanOrEqual(g);
      expect(g).toBeGreaterThanOrEqual(r);
      expect(b - r).toBeLessThanOrEqual(16);
      for (const text of ["text", "text-secondary"]) {
        expect(
          contrastRatio(tokens[`--color-${text}`], background),
        ).toBeGreaterThanOrEqual(9);
      }
      for (const text of ["text-muted", "placeholder"]) {
        expect(
          contrastRatio(tokens[`--color-${text}`], background),
        ).toBeGreaterThanOrEqual(4.5);
      }
      expect(
        contrastRatio(tokens["--color-text-faint"], background),
      ).toBeGreaterThanOrEqual(2.5);
    }
    for (const background of ["primary", "primary-hover"]) {
      expect(
        contrastRatio(
          tokens[`--color-${background}`],
          tokens["--color-on-primary"],
        ),
      ).toBeGreaterThanOrEqual(4.5);
    }
  }

  // Light mode uses a pure #FFFFFF canvas with recessed #F5F6F8 sidebar and #F3F5F8 control wells so inputs inside #FFFFFF cards never vanish.
  const lightTokens = themeTokens(defaultAppearance().light);
  const darkTokens = themeTokens(defaultAppearance().dark);
  expect(darkTokens["--color-code-inline-bg"].toUpperCase()).toBe("#202228");
  expect(darkTokens["--color-code-inline-fg"].toUpperCase()).toBe("#E6EAF2");
  expect(lightTokens["--color-code-inline-bg"].toUpperCase()).toBe("#F2F4F7");
  expect(lightTokens["--color-code-inline-fg"].toUpperCase()).toBe("#1F242D");
  expect(lightTokens["--color-canvas"]).toBe("#FFFFFF");
  expect(lightTokens["--color-card"].toUpperCase()).toBe("#FFFFFF");
  expect(lightTokens["--color-composer"].toUpperCase()).toBe("#FFFFFF");
  expect(lightTokens["--color-control-bg"].toUpperCase()).not.toBe("#FFFFFF");
  expect(
    contrastRatio(lightTokens["--color-sidebar"], "#FFFFFF"),
  ).toBeGreaterThan(1.03);
  expect(
    contrastRatio(lightTokens["--color-control-bg"], "#FFFFFF"),
  ).toBeGreaterThan(1.03);
  expect(lightTokens["--color-action"].toUpperCase()).toBe("#15171A");

  // Every built-in preset across Dark and Light keeps a strictly monotonic 5-tier ink hierarchy (strong > primary >= secondary >= muted > faint).
  for (const kind of ["dark", "light"] as const) {
    for (const [name, preset] of Object.entries(presets[kind])) {
      const tokens = themeTokens({
        ...defaultAppearance()[kind],
        ...preset,
      });
      const canvas = tokens["--color-canvas"];
      const cStrong = contrastRatio(tokens["--color-text-strong"], canvas);
      const cPrimary = contrastRatio(tokens["--color-text"], canvas);
      const cSecondary = contrastRatio(
        tokens["--color-text-secondary"],
        canvas,
      );
      const cMuted = contrastRatio(tokens["--color-text-muted"], canvas);
      const cFaint = contrastRatio(tokens["--color-text-faint"], canvas);
      expect(cStrong, `${kind}:${name} strong > primary`).toBeGreaterThan(
        cPrimary,
      );
      expect(
        cPrimary,
        `${kind}:${name} primary >= secondary`,
      ).toBeGreaterThanOrEqual(cSecondary);
      expect(
        cSecondary,
        `${kind}:${name} secondary >= muted`,
      ).toBeGreaterThanOrEqual(cMuted);
      expect(cMuted, `${kind}:${name} muted > faint`).toBeGreaterThan(cFaint);
    }
  }

  // Built-in third-party presets apply their own official syntax, status, diff, and 16-color ANSI tokens instead of one static global palette.
  const catppuccinDark = themeTokens({
    ...defaultAppearance().dark,
    ...presets.dark.Catppuccin,
  });
  const gruvboxDark = themeTokens({
    ...defaultAppearance().dark,
    ...presets.dark.Gruvbox,
  });
  expect(catppuccinDark["--color-sidebar"].toUpperCase()).toBe("#181825");
  expect(gruvboxDark["--color-sidebar"].toUpperCase()).toBe("#1D2021");
  expect(catppuccinDark["--color-code-keyword"]).not.toBe(
    gruvboxDark["--color-code-keyword"],
  );
  expect(catppuccinDark["--color-success"]).not.toBe(
    gruvboxDark["--color-success"],
  );
  expect(catppuccinDark["--color-diff-add-sign"]).not.toBe(
    gruvboxDark["--color-diff-add-sign"],
  );
  expect(catppuccinDark["--color-ansi-1"]).not.toBe(
    gruvboxDark["--color-ansi-1"],
  );
});

it("opens one file picker and applies the documented JSON without a second import panel", async () => {
  const view = render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const file = screen.getByLabelText("导入主题 JSON 文件") as HTMLInputElement;
  const open = vi.spyOn(file, "click").mockImplementation(() => {});
  const importBtn = screen.getByRole("button", { name: "导入" });
  const copyBtn = screen.getByRole("button", { name: "复制主题" });
  const presetTrigger = screen.getByRole("combobox", { name: "主题预设" });
  const controlsCard = view.container.querySelector("#appearance-controls");
  expect(controlsCard?.contains(importBtn)).toBe(true);
  expect(controlsCard?.contains(copyBtn)).toBe(true);
  expect(controlsCard?.contains(presetTrigger)).toBe(true);
  expect(
    Boolean(
      importBtn.compareDocumentPosition(copyBtn) &
      Node.DOCUMENT_POSITION_FOLLOWING,
    ),
  ).toBe(true);
  expect(
    Boolean(
      copyBtn.compareDocumentPosition(presetTrigger) &
      Node.DOCUMENT_POSITION_FOLLOWING,
    ),
  ).toBe(true);
  fireEvent.click(importBtn);
  expect(open).toHaveBeenCalledOnce();
  expect(screen.queryByText("导入并应用")).toBeNull();
  expect(screen.queryByText("选择 JSON 文件")).toBeNull();
  expect(view.container.querySelector("textarea:not([readonly])")).toBeNull();
  expect(file.hidden).toBe(true);
  expect(parseAppearance(JSON.stringify(exampleTheme))).toEqual(
    defaultAppearance(),
  );
  fireEvent.change(screen.getByRole("textbox", { name: "强调色" }), {
    target: { value: "#123456" },
  });
  await act(async () =>
    fireEvent.change(file, {
      target: {
        files: [{ size: 1000, text: async () => JSON.stringify(exampleTheme) }],
      },
    }),
  );
  expect(readAppearance().settings).toEqual(defaultAppearance());
  expect(file.value).toBe("");
  // Selecting the same file again remains possible after its input value is reset.
  await act(async () =>
    fireEvent.change(file, {
      target: {
        files: [{ size: 1000, text: async () => JSON.stringify(exampleTheme) }],
      },
    }),
  );
  expect(readAppearance().settings).toEqual(defaultAppearance());
});

it("keeps the current theme on cancellation, oversized files and read failure", async () => {
  const original = defaultAppearance();
  original.dark.accent = "#123456";
  saveAppearance(original);
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const input = screen.getByLabelText("导入主题 JSON 文件");
  const read = vi.fn();
  await act(async () => fireEvent.change(input, { target: { files: [] } }));
  expect(readAppearance().settings).toEqual(original);
  await act(async () =>
    fireEvent.change(input, {
      target: { files: [{ size: 32769, text: read }] },
    }),
  );
  expect(read).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toContain("32 KB");
  await act(async () =>
    fireEvent.change(input, {
      target: {
        files: [
          {
            size: 20,
            text: async () => {
              throw new Error("unreadable");
            },
          },
        ],
      },
    }),
  );
  expect(screen.getByRole("alert").textContent).toContain("无法读取");
  expect(readAppearance().settings).toEqual(original);
});

it("copies a complete importable theme in WebKit and restores focus without exposing another editor", async () => {
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  let copied = "";
  const copy = vi.fn(() => {
    copied = (document.activeElement as HTMLTextAreaElement).value;
    return true;
  });
  Object.defineProperty(document, "execCommand", {
    configurable: true,
    value: copy,
  });
  const button = screen.getByRole("button", { name: "复制主题" });
  button.focus();
  await act(async () => fireEvent.click(button));
  expect(copy).toHaveBeenCalledWith("copy");
  expect(parseAppearance(copied)).toEqual(defaultAppearance());
  expect(document.activeElement).toBe(button);
  expect(document.querySelector("textarea:not([readonly])")).toBeNull();
  expect(screen.getByText(/已复制完整主题 JSON/)).toBeTruthy();
});

it("uses the modern clipboard fallback and reports failure without claiming a successful copy", async () => {
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const write = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(document, "execCommand", {
    configurable: true,
    value: () => false,
  });
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: write },
  });
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "复制主题" })),
  );
  expect(parseAppearance(write.mock.calls[0][0])).toEqual(defaultAppearance());
  write.mockRejectedValue(new Error("denied"));
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "复制主题" })),
  );
  expect(screen.getByRole("alert").textContent).toContain("无法写入剪贴板");
  expect(screen.queryByText(/已复制完整主题 JSON/)).toBeNull();
  expect(document.querySelector("textarea:not([readonly])")).toBeNull();
});

it("checks contrast across elevated/card surfaces and boosts derived text when foreground barely clears canvas", () => {
  for (const kind of ["light", "dark"] as const) {
    for (const preset of Object.values(presets[kind])) {
      expect(
        minimumThemeContrast({
          ...defaultAppearance()[kind],
          ...preset,
        }),
      ).toBeGreaterThanOrEqual(4.5);
    }
  }

  const settings = defaultAppearance();
  settings.dark.background = "#181818";
  settings.dark.foreground = "#828282";
  const tokens = themeTokens(settings.dark);
  expect(
    contrastRatio(tokens["--color-canvas"], tokens["--color-text"]),
  ).toBeGreaterThanOrEqual(4.5);
  expect(
    contrastRatio(tokens["--color-text-secondary"], tokens["--color-elevated"]),
  ).toBeGreaterThanOrEqual(4.5);
  expect(
    contrastRatio(tokens["--color-text-muted"], tokens["--color-elevated"]),
  ).toBeGreaterThanOrEqual(3.6);
  expect(minimumThemeContrast(settings.dark)).toBeLessThan(4.5);

  saveAppearance(settings);
  render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  expect(screen.getByText(/当前文字与界面层对比度较低/)).toBeTruthy();

  const customTeal = {
    ...defaultAppearance().dark,
    background: "#00C090",
    foreground: "#050505",
    contrast: 50,
  };
  const tealTokens = themeTokens(customTeal);
  expect(minimumThemeContrast(customTeal)).toBeGreaterThanOrEqual(4.5);
  for (const surface of [
    tealTokens["--color-canvas"],
    tealTokens["--color-sidebar"].slice(0, 7),
    tealTokens["--color-surface"],
    tealTokens["--color-card"],
    tealTokens["--color-elevated"],
    tealTokens["--color-input"],
    tealTokens["--color-composer"],
  ]) {
    expect(
      contrastRatio(tealTokens["--color-text-secondary"], surface),
    ).toBeGreaterThanOrEqual(4.5);
    expect(
      contrastRatio(tealTokens["--color-text-muted"], surface),
    ).toBeGreaterThanOrEqual(3.6);
  }
});

it("keeps tinted palette sidebars visibly aligned with the chosen background hue and reveals scrollbars only while scrolling", () => {
  vi.useFakeTimers();
  try {
    const material = {
      ...defaultAppearance().dark,
      ...presets.dark.Material,
    };
    const tokens = themeTokens(material);
    const sidebarHex = tokens["--color-sidebar"].slice(0, 7);
    const [r, g, b] = [
      parseInt(sidebarHex.slice(1, 3), 16),
      parseInt(sidebarHex.slice(3, 5), 16),
      parseInt(sidebarHex.slice(5, 7), 16),
    ];
    // Material (#1E272C) sidebar and elevated hover/popover surfaces stay in the same slate-blue family without a stark brightness cliff.
    expect(b).toBeGreaterThan(g);
    expect(g).toBeGreaterThan(r);
    expect(r).toBeGreaterThanOrEqual(20);
    expect(contrastRatio(tokens["--color-elevated"], sidebarHex)).toBeLessThan(
      1.35,
    );

    const view = render(
      <AppearanceProvider>
        <div data-testid="scroller" style={{ overflow: "auto" }} />
      </AppearanceProvider>,
    );
    const scroller = screen.getByTestId("scroller");
    expect(scroller.dataset.scrollActive).toBeUndefined();
    fireEvent.scroll(scroller);
    expect(scroller.dataset.scrollActive).toBe("true");
    act(() => {
      vi.advanceTimersByTime(800);
    });
    expect(scroller.dataset.scrollActive).toBeUndefined();
    view.unmount();
  } finally {
    vi.useRealTimers();
  }
});

it("derives a cohesive monotonic border and focus-ring ramp without stark white cliffs across all presets", () => {
  for (const kind of ["dark", "light"] as const) {
    for (const preset of Object.values(presets[kind])) {
      for (const contrast of [0, 50, 100]) {
        const tokens = themeTokens({
          ...defaultAppearance()[kind],
          ...preset,
          contrast,
        });
        const canvas = tokens["--color-canvas"];
        const rSubtle = contrastRatio(tokens["--color-border-subtle"], canvas);
        const rBorder = contrastRatio(tokens["--color-border"], canvas);
        const rStrong = contrastRatio(tokens["--color-border-strong"], canvas);
        const rFocus = contrastRatio(tokens["--color-focus-ring"], canvas);
        expect(rBorder).toBeGreaterThan(rSubtle);
        expect(rStrong).toBeGreaterThan(rBorder);
        expect(rFocus).toBeGreaterThan(rStrong);
        // Focus ring stays calm and proportional instead of jumping to #FFFFFF / #000000.
        expect(rFocus).toBeLessThan(4.5);
        expect(tokens["--shadow-well"]).toContain(tokens["--color-border"]);
        expect(tokens["--focus-ring-inset"]).toContain(
          tokens["--color-focus-ring"],
        );

        // Brand badge text (--color-brand-text) must clear WCAG AA >= 4.5:1 over sRGB-composited --color-brand-soft.
        const soft = tokens["--color-brand-soft"];
        const softAlpha = parseInt(soft.slice(7, 9), 16) / 255;
        const softRgb = [
          parseInt(soft.slice(1, 3), 16),
          parseInt(soft.slice(3, 5), 16),
          parseInt(soft.slice(5, 7), 16),
        ];
        for (const baseHex of [
          tokens["--color-canvas"],
          tokens["--color-sidebar"].slice(0, 7),
          tokens["--color-surface"],
          tokens["--color-card"],
          tokens["--color-elevated"],
        ]) {
          const baseRgb = [
            parseInt(baseHex.slice(1, 3), 16),
            parseInt(baseHex.slice(3, 5), 16),
            parseInt(baseHex.slice(5, 7), 16),
          ];
          const composited =
            "#" +
            [0, 1, 2]
              .map((i) =>
                Math.round(
                  baseRgb[i] * (1 - softAlpha) + softRgb[i] * softAlpha,
                )
                  .toString(16)
                  .padStart(2, "0"),
              )
              .join("");
          expect(
            contrastRatio(tokens["--color-brand-text"], composited),
          ).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
  }
});

it("keeps link text, status badges, diff stats, syntax tokens, custom textStrong, and high-contrast presets >= 4.5:1", () => {
  expect(tokensCss).toContain("--accent: var(--color-brand-text);");
  const defaultDarkTokens = themeTokens(defaultAppearance().dark);
  const cssFallbacks = Object.fromEntries(
    Array.from(
      tokensCss.matchAll(/^\s*(--color-[a-z0-9-]+):\s*(#[0-9a-f]{6,8});/gim),
      ([, key, val]) => [key, val.toLowerCase()],
    ),
  );
  expect(Object.keys(cssFallbacks).length).toBeGreaterThanOrEqual(80);
  const expectedFallbacks = Object.fromEntries(
    Object.keys(cssFallbacks).map((key) => [
      key,
      defaultDarkTokens[key]?.toLowerCase(),
    ]),
  );
  expect(cssFallbacks).toEqual(expectedFallbacks);

  const compositeHex = (baseHex: string, overHex: string, alpha: number) => {
    const b = [
      parseInt(baseHex.slice(1, 3), 16),
      parseInt(baseHex.slice(3, 5), 16),
      parseInt(baseHex.slice(5, 7), 16),
    ];
    const o = [
      parseInt(overHex.slice(1, 3), 16),
      parseInt(overHex.slice(3, 5), 16),
      parseInt(overHex.slice(5, 7), 16),
    ];
    return (
      "#" +
      [0, 1, 2]
        .map((i) =>
          Math.round(b[i] * (1 - alpha) + o[i] * alpha)
            .toString(16)
            .padStart(2, "0"),
        )
        .join("")
    );
  };

  for (const kind of ["dark", "light"] as const) {
    for (const [presetName, preset] of Object.entries(presets[kind])) {
      for (const contrast of [0, 25, 50, 75, 100]) {
        const theme = {
          ...defaultAppearance()[kind],
          ...preset,
          contrast,
        };
        expect(
          minimumThemeContrast(theme),
          `${kind} ${presetName} @ contrast=${contrast}`,
        ).toBeGreaterThanOrEqual(4.5);

        const tokens = themeTokens(theme);
        const surfaces = [
          tokens["--color-canvas"],
          tokens["--color-sidebar"].slice(0, 7),
          tokens["--color-surface"],
          tokens["--color-card"],
          tokens["--color-elevated"],
          tokens["--color-input"],
          tokens["--color-composer"],
        ];
        const tableMix = compositeHex(
          tokens["--color-canvas"],
          tokens["--color-card"],
          0.52,
        );

        // Ordinary Markdown links / file links (`--accent` -> `--color-brand-text`) >= 4.5:1 across prose, cards, user bubbles, tables, and composer.
        for (const s of [...surfaces, tableMix]) {
          expect(
            contrastRatio(tokens["--color-brand-text"], s),
            `link ${kind} ${presetName} on ${s}`,
          ).toBeGreaterThanOrEqual(4.5);
        }

        // Status tokens (`--color-success`, `--color-warning`, `--color-danger`, `--color-unread`) >= 4.5:1 on surfaces AND their own tinted badges/banners.
        for (const [tokenKey, alpha] of [
          ["--color-success", 0.14],
          ["--color-warning", 0.14],
          ["--color-danger", 0.14],
          ["--color-unread", 0.1],
        ] as const) {
          const statusHex = tokens[tokenKey];
          for (const s of surfaces) {
            expect(
              contrastRatio(statusHex, s),
              `${tokenKey} ${kind} ${presetName} on ${s}`,
            ).toBeGreaterThanOrEqual(4.5);
            expect(
              contrastRatio(statusHex, compositeHex(s, statusHex, alpha)),
              `${tokenKey} ${kind} ${presetName} self-tinted on ${s}`,
            ).toBeGreaterThanOrEqual(4.5);
          }
        }

        // Syntax tokens (`keyword`, `string`, `number`, `type`, `comment`), plain diff code, signs,
        // and double-composited gutter line numbers >= 4.5:1 across plain code AND tinted diff rows
        // in both Workspace Unified/Split (`--workspace-bg` & `--color-canvas`) and Tool Preview (`--color-input`).
        const compositeRgba = (baseHex: string, rgbaHex: string) => {
          if (rgbaHex.length <= 7) return rgbaHex;
          const alpha = parseInt(rgbaHex.slice(7, 9), 16) / 255;
          return compositeHex(baseHex, rgbaHex.slice(0, 7), alpha);
        };
        const workspaceBg = compositeHex(
          tokens["--color-shell"],
          tokens["--color-canvas"],
          0.78,
        );
        const diffBases = [
          tokens["--color-input"],
          tokens["--color-canvas"],
          workspaceBg,
          tokens["--color-surface"],
          tokens["--color-card"],
        ];
        const addRows = diffBases.map((b) =>
          compositeRgba(b, tokens["--color-diff-add-bg"]),
        );
        const delRows = diffBases.map((b) =>
          compositeRgba(b, tokens["--color-diff-del-bg"]),
        );
        const hunkRows = diffBases.map((b) =>
          compositeRgba(b, tokens["--color-diff-hunk-bg"]),
        );

        for (const codeKey of [
          "--color-code-keyword",
          "--color-code-string",
          "--color-code-number",
          "--color-code-type",
          "--color-code-comment",
        ] as const) {
          for (const s of [...diffBases, ...addRows, ...delRows]) {
            expect(
              contrastRatio(tokens[codeKey], s),
              `${codeKey} ${kind} ${presetName}@${contrast} on ${s}`,
            ).toBeGreaterThanOrEqual(4.5);
          }
        }

        for (const s of [...addRows, ...delRows]) {
          expect(
            contrastRatio(tokens["--color-diff-code-fg"], s),
            `diff-code-fg ${kind} ${presetName}@${contrast} on ${s}`,
          ).toBeGreaterThanOrEqual(4.5);
        }
        for (const s of [
          ...hunkRows,
          workspaceBg,
          tokens["--color-canvas"],
          compositeHex(tokens["--color-input"], tokens["--color-text"], 0.025),
        ]) {
          expect(
            contrastRatio(tokens["--color-code-comment"], s),
            `hunk/context-gutter ${kind} ${presetName}@${contrast} on ${s}`,
          ).toBeGreaterThanOrEqual(4.5);
        }
        for (const rowBg of addRows) {
          expect(
            contrastRatio(tokens["--color-diff-add-sign"], rowBg),
            `diff-add-sign ${kind} ${presetName}@${contrast} on ${rowBg}`,
          ).toBeGreaterThanOrEqual(4.5);
          const gutterBg = compositeRgba(
            rowBg,
            tokens["--color-diff-add-gutter-bg"],
          );
          const renderedGutterFg = compositeRgba(
            gutterBg,
            tokens["--color-diff-add-gutter-fg"],
          );
          expect(
            contrastRatio(renderedGutterFg, gutterBg),
            `diff-add-gutter-fg ${kind} ${presetName}@${contrast} on ${gutterBg}`,
          ).toBeGreaterThanOrEqual(4.5);
        }
        for (const rowBg of delRows) {
          expect(
            contrastRatio(tokens["--color-diff-del-sign"], rowBg),
            `diff-del-sign ${kind} ${presetName}@${contrast} on ${rowBg}`,
          ).toBeGreaterThanOrEqual(4.5);
          const gutterBg = compositeRgba(
            rowBg,
            tokens["--color-diff-del-gutter-bg"],
          );
          const renderedGutterFg = compositeRgba(
            gutterBg,
            tokens["--color-diff-del-gutter-fg"],
          );
          expect(
            contrastRatio(renderedGutterFg, gutterBg),
            `diff-del-gutter-fg ${kind} ${presetName}@${contrast} on ${gutterBg}`,
          ).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
  }

  // Custom dark-ink-on-mid-gray (#888888 / #111111) and customTeal (#00C090 / #050505) must darken `--color-text-strong` rather than lightening toward #606060.
  for (const custom of [
    {
      ...defaultAppearance().dark,
      background: "#888888",
      foreground: "#111111",
      accent: "#FF9940",
    },
    {
      ...defaultAppearance().dark,
      background: "#00C090",
      foreground: "#050505",
      accent: "#FFE066",
    },
  ]) {
    const tokens = themeTokens(custom);
    expect(minimumThemeContrast(custom)).toBeGreaterThanOrEqual(4.5);
    for (const s of [
      tokens["--color-canvas"],
      tokens["--color-card"],
      tokens["--color-elevated"],
    ]) {
      expect(
        contrastRatio(tokens["--color-text-strong"], s),
      ).toBeGreaterThanOrEqual(contrastRatio(tokens["--color-text"], s));
      expect(
        contrastRatio(tokens["--color-brand-text"], s),
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(tokens["--color-success"], s),
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        contrastRatio(tokens["--color-code-number"], tokens["--color-input"]),
      ).toBeGreaterThanOrEqual(4.5);
    }
  }
});
