// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import exampleTheme from "../../../docs/themes/latte-default.json";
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

  // Previous interim amber Latte defaults also migrate cleanly to Glacier Slate Blue.
  localStorage.removeItem("latte-work.appearance.editorial-v2");
  const interim = defaultAppearance();
  interim.dark = {
    ...interim.dark,
    accent: "#E5A454",
    background: "#121212",
    foreground: "#F2F2F2",
  };
  interim.light = {
    ...interim.light,
    accent: "#A66022",
    background: "#FFFFFF",
    foreground: "#0F0F0F",
  };
  localStorage.setItem(APPEARANCE_KEY, JSON.stringify(interim));
  expect(readAppearance().settings.dark.accent).toBe("#7CA6F2");
  expect(readAppearance().settings.light.accent).toBe("#2B5CD9");
  expect(
    themeTokens(defaultAppearance().dark)["--shadow-composer-focus"],
  ).toContain("0 0 0 1.5px #7CA6F212");
  expect(
    themeTokens(defaultAppearance().light)["--shadow-composer-focus"],
  ).toContain("0 0 0 1.5px #2B5CD910");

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
    accent: "#7CA6F2",
    background: "#161514",
    foreground: "#F2F0EC",
  });
  expect(presets.light.Continue).toEqual({
    accent: "#2B5CD9",
    background: "#F8F7F4",
    foreground: "#181816",
  });

  for (const kind of ["light", "dark"] as const) {
    const tokens = themeTokens(defaultAppearance()[kind]);
    const canvas = tokens["--color-canvas"];
    const rPrimary = contrastRatio(tokens["--color-text"], canvas);
    const rSecondary = contrastRatio(tokens["--color-text-secondary"], canvas);
    const rMuted = contrastRatio(tokens["--color-text-muted"], canvas);
    const rFaint = contrastRatio(tokens["--color-text-faint"], canvas);

    // Editorial luminosity separation: secondary and muted step down decisively while clearing WCAG AA >= 4.5:1.
    expect(rPrimary - rSecondary).toBeGreaterThan(6.5);
    expect(rSecondary - rMuted).toBeGreaterThan(2.5);
    expect(rMuted).toBeGreaterThanOrEqual(4.8);
    expect(rFaint).toBeLessThan(rMuted);

    for (const surface of [
      "canvas",
      "sidebar",
      "surface",
      "elevated",
      "input",
      "composer",
    ]) {
      const background = tokens[`--color-${surface}`];
      // Default Warm Obsidian / Warm Alabaster surfaces stay ultra-restrained neutral warm stone (never garish tint).
      const r = parseInt(background.slice(1, 3), 16);
      const g = parseInt(background.slice(3, 5), 16);
      const b = parseInt(background.slice(5, 7), 16);
      expect(r).toBeGreaterThanOrEqual(g);
      expect(g).toBeGreaterThanOrEqual(b);
      expect(r - b).toBeLessThanOrEqual(8);
      for (const text of ["text", "text-secondary"]) {
        expect(
          contrastRatio(tokens[`--color-${text}`], background),
        ).toBeGreaterThanOrEqual(6);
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

  // Light mode lifts Card, Composer, and form controls to crisp #FFFFFF floating over Warm Alabaster canvas and recessed sidebar.
  const lightTokens = themeTokens(defaultAppearance().light);
  expect(lightTokens["--color-canvas"]).toBe("#F8F7F4");
  expect(lightTokens["--color-card"].toUpperCase()).toBe("#FFFFFF");
  expect(lightTokens["--color-composer"].toUpperCase()).toBe("#FFFFFF");
  expect(lightTokens["--color-control-bg"].toUpperCase()).toBe("#FFFFFF");
  expect(
    contrastRatio(lightTokens["--color-sidebar"], "#FFFFFF"),
  ).toBeGreaterThan(contrastRatio(lightTokens["--color-canvas"], "#FFFFFF"));
  expect(lightTokens["--color-action"].toUpperCase()).toBe("#181816");
});

it("opens one file picker and applies the documented JSON without a second import panel", async () => {
  const view = render(
    <AppearanceProvider>
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const file = screen.getByLabelText("导入主题 JSON 文件") as HTMLInputElement;
  const open = vi.spyOn(file, "click").mockImplementation(() => {});
  fireEvent.click(screen.getByRole("button", { name: "导入" }));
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
