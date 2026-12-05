export type ThemeMode = "system" | "light" | "dark";
export type ThemeKind = "light" | "dark";
export type FontChoice = "system" | "sans" | "serif" | "mono";
export type FontWeight = "400" | "500" | "600";
export interface ThemeConfig {
  accent: string;
  background: string;
  foreground: string;
  contrast: number;
  translucentSidebar: boolean;
  uiFont: FontChoice;
  contentFont: FontChoice | "inherit";
  codeFont: "system" | "menlo" | "consolas";
  uiWeight: FontWeight;
  contentWeight: FontWeight;
  codeWeight: FontWeight;
}
export interface Appearance {
  version: 1;
  mode: ThemeMode;
  light: ThemeConfig;
  dark: ThemeConfig;
}
export const APPEARANCE_KEY = "latte-work.appearance.v1";
export const APPEARANCE_MIGRATED_KEY = "latte-work.appearance.migrated-v1";
const INTERIM_EDITORIAL_SERIF_KEY = "latte-work.appearance.editorial-v2";
export const APPEARANCE_EVENT = "latte-work:appearance";
export const MAX_THEME_BYTES = 32 * 1024;
export const fonts = {
  system:
    '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter Variable", "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei UI", sans-serif',
  sans: '"Inter Variable", -apple-system, BlinkMacSystemFont, Arial, "PingFang SC", "Hiragino Sans GB", sans-serif',
  serif:
    '"Newsreader Variable", "New York", Georgia, "Songti SC", "STSong", "Noto Serif CJK SC", serif',
  mono: 'ui-monospace, "SF Mono", "SFMono-Regular", "JetBrains Mono Variable", Menlo, Consolas, "PingFang SC", "Hiragino Sans GB", monospace',
};
export const codeFonts = {
  system: fonts.mono,
  menlo: 'Menlo, Monaco, "PingFang SC", "Courier New", monospace',
  consolas: 'Consolas, "PingFang SC", "Courier New", monospace',
};
export const presets: Record<
  ThemeKind,
  Record<string, Pick<ThemeConfig, "accent" | "background" | "foreground">>
> = {
  dark: {
    Continue: {
      accent: "#7CA6F2",
      background: "#161514",
      foreground: "#F2F0EC",
    },
    Material: {
      accent: "#82AAFF",
      background: "#1E272C",
      foreground: "#F5F7FA",
    },
    GitHub: {
      accent: "#58A6FF",
      background: "#0D1117",
      foreground: "#E6EDF3",
    },
    One: {
      accent: "#61AFEF",
      background: "#21252B",
      foreground: "#E6EAF2",
    },
    "Tokyo Night": {
      accent: "#7AA2F7",
      background: "#1A1B26",
      foreground: "#E1E7FA",
    },
    Catppuccin: {
      accent: "#CBA6F7",
      background: "#1E1E2E",
      foreground: "#E6E9F8",
    },
    Nord: {
      accent: "#88C0D0",
      background: "#242933",
      foreground: "#ECEFF4",
    },
    "Rosé Pine": {
      accent: "#EBBCBA",
      background: "#191724",
      foreground: "#E6E4F5",
    },
    Ayu: {
      accent: "#FFAD66",
      background: "#131721",
      foreground: "#E6E1CF",
    },
    Solarized: {
      accent: "#55B2F5",
      background: "#002B36",
      foreground: "#EEE8D5",
    },
    Everforest: {
      accent: "#A7C080",
      background: "#232A2E",
      foreground: "#EAE4CA",
    },
    Gruvbox: {
      accent: "#FABD2F",
      background: "#1D2021",
      foreground: "#EBDBB2",
    },
  },
  light: {
    Continue: {
      accent: "#2B5CD9",
      background: "#F8F7F4",
      foreground: "#181816",
    },
    Material: {
      accent: "#2962FF",
      background: "#F7F9FB",
      foreground: "#263238",
    },
    GitHub: {
      accent: "#0969DA",
      background: "#F6F8FA",
      foreground: "#1F2328",
    },
    One: {
      accent: "#2F6FEB",
      background: "#FAFAFA",
      foreground: "#23272E",
    },
    "Tokyo Night": {
      accent: "#2B6CB0",
      background: "#F2F4F8",
      foreground: "#1F2335",
    },
    Catppuccin: {
      accent: "#5C6BC0",
      background: "#EFF1F5",
      foreground: "#1E2030",
    },
    Nord: {
      accent: "#4C6A92",
      background: "#ECEFF4",
      foreground: "#2E3440",
    },
    "Rosé Pine": {
      accent: "#A84A67",
      background: "#FAF4ED",
      foreground: "#26233A",
    },
    Ayu: {
      accent: "#B35000",
      background: "#FCFCFD",
      foreground: "#24292F",
    },
    Solarized: {
      accent: "#1E70B8",
      background: "#FDF6E3",
      foreground: "#073642",
    },
    Everforest: {
      accent: "#357A24",
      background: "#FAF6E8",
      foreground: "#2D353B",
    },
    Gruvbox: {
      accent: "#AF3A03",
      background: "#FBF1C7",
      foreground: "#282828",
    },
  },
};

const LEGACY_LATTE_DEFAULTS: Record<
  ThemeKind,
  ReadonlyArray<Pick<ThemeConfig, "accent" | "background" | "foreground">>
> = {
  dark: [
    { accent: "#F2F2F2", background: "#181818", foreground: "#F2F2F2" },
    { accent: "#E0A458", background: "#161616", foreground: "#F0F0F0" },
    { accent: "#E5A454", background: "#121212", foreground: "#F2F2F2" },
    { accent: "#7CA6F2", background: "#121212", foreground: "#F2F2F2" },
  ],
  light: [
    { accent: "#2563EB", background: "#FFFFFF", foreground: "#181818" },
    { accent: "#A66022", background: "#FFFFFF", foreground: "#111111" },
    { accent: "#A66022", background: "#FFFFFF", foreground: "#0F0F0F" },
    { accent: "#2B5CD9", background: "#FFFFFF", foreground: "#0F0F0F" },
  ],
};

function migrateLegacyDefaultTheme(
  kind: ThemeKind,
  theme: ThemeConfig,
): ThemeConfig {
  const isLegacyDefault = LEGACY_LATTE_DEFAULTS[kind].some(
    (legacy) =>
      theme.accent === legacy.accent &&
      theme.background === legacy.background &&
      theme.foreground === legacy.foreground,
  );
  return isLegacyDefault ? { ...theme, ...presets[kind].Continue } : theme;
}

export function migrateLegacyAppearance(
  settings: Appearance,
  hadInterimEditorialSerif = false,
): Appearance {
  let light = migrateLegacyDefaultTheme("light", settings.light);
  let dark = migrateLegacyDefaultTheme("dark", settings.dark);
  if (light.uiFont === "system" && dark.uiFont === "system") {
    if (
      hadInterimEditorialSerif &&
      light.contentFont === "serif" &&
      dark.contentFont === "serif"
    ) {
      light = { ...light, contentFont: "inherit" };
      dark = { ...dark, contentFont: "inherit" };
    }
    if (light.uiWeight === "400" && dark.uiWeight === "400") {
      light = { ...light, uiWeight: "500" };
      dark = { ...dark, uiWeight: "500" };
    }
  }
  return light === settings.light && dark === settings.dark
    ? settings
    : { ...settings, light, dark };
}
export function defaultTheme(kind: ThemeKind): ThemeConfig {
  return {
    ...presets[kind].Continue,
    contrast: 50,
    translucentSidebar: false,
    uiFont: "system",
    contentFont: "inherit",
    codeFont: "system",
    uiWeight: "500",
    contentWeight: "400",
    codeWeight: "400",
  };
}
export function defaultAppearance(): Appearance {
  return {
    version: 1,
    mode: "system",
    light: defaultTheme("light"),
    dark: defaultTheme("dark"),
  };
}
export function isColor(value: unknown): value is string {
  return typeof value === "string" && /^#[\da-f]{6}$/i.test(value);
}
function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function choice(value: unknown, choices: string[]): boolean {
  return typeof value === "string" && choices.includes(value);
}
function parseTheme(value: unknown): ThemeConfig {
  if (
    !record(value) ||
    ![value.accent, value.background, value.foreground].every(isColor) ||
    typeof value.contrast !== "number" ||
    !Number.isFinite(value.contrast) ||
    value.contrast < 0 ||
    value.contrast > 100 ||
    typeof value.translucentSidebar !== "boolean" ||
    !choice(value.uiFont, ["system", "sans", "serif", "mono"]) ||
    !choice(value.contentFont, [
      "inherit",
      "system",
      "sans",
      "serif",
      "mono",
    ]) ||
    !choice(value.codeFont, ["system", "menlo", "consolas"]) ||
    ![value.uiWeight, value.contentWeight, value.codeWeight].every(
      (v) => typeof v === "string" && ["400", "500", "600"].includes(v),
    )
  ) {
    throw new Error("主题字段无效，请使用从 Continue 复制的主题 JSON。");
  }
  // Copy only known fields; imported data is never interpreted as CSS or HTML.
  return {
    accent: String(value.accent).toUpperCase(),
    background: String(value.background).toUpperCase(),
    foreground: String(value.foreground).toUpperCase(),
    contrast: value.contrast,
    translucentSidebar: value.translucentSidebar,
    uiFont: value.uiFont as FontChoice,
    contentFont: value.contentFont as ThemeConfig["contentFont"],
    codeFont: value.codeFont as ThemeConfig["codeFont"],
    uiWeight: value.uiWeight as FontWeight,
    contentWeight: value.contentWeight as FontWeight,
    codeWeight: value.codeWeight as FontWeight,
  };
}
export function parseAppearance(text: string): Appearance {
  if (new TextEncoder().encode(text).length > MAX_THEME_BYTES)
    throw new Error("主题文件不能超过 32 KB。");
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error("JSON 格式不正确。");
  }
  if (
    !record(value) ||
    value.version !== 1 ||
    !choice(value.mode, ["system", "light", "dark"])
  ) {
    throw new Error("不支持的主题格式或版本。");
  }
  return {
    version: 1,
    mode: value.mode as ThemeMode,
    light: parseTheme(value.light),
    dark: parseTheme(value.dark),
  };
}
export function readAppearance(): { settings: Appearance; error: string } {
  try {
    const raw = localStorage.getItem(APPEARANCE_KEY);
    if (!raw) {
      return { settings: defaultAppearance(), error: "" };
    }
    const parsed = parseAppearance(raw);
    if (localStorage.getItem(APPEARANCE_MIGRATED_KEY)) {
      return { settings: parsed, error: "" };
    }
    const hadInterimEditorialSerif =
      localStorage.getItem(INTERIM_EDITORIAL_SERIF_KEY) === "1";
    return {
      settings: migrateLegacyAppearance(parsed, hadInterimEditorialSerif),
      error: "",
    };
  } catch {
    return {
      settings: defaultAppearance(),
      error: "无法读取已保存的外观，当前使用默认主题。重新调整后可保存。",
    };
  }
}
export function saveAppearance(settings: Appearance): string {
  try {
    localStorage.setItem(APPEARANCE_KEY, JSON.stringify(settings));
    localStorage.setItem(APPEARANCE_MIGRATED_KEY, "1");
    localStorage.removeItem(INTERIM_EDITORIAL_SERIF_KEY);
    return "";
  } catch {
    return "外观已应用，但无法保存到本机。重启后可能丢失。";
  }
}
export function resolveTheme(mode: ThemeMode, systemDark: boolean): ThemeKind {
  return mode === "system" ? (systemDark ? "dark" : "light") : mode;
}

function rgb(color: string): [number, number, number] {
  return [
    parseInt(color.slice(1, 3), 16),
    parseInt(color.slice(3, 5), 16),
    parseInt(color.slice(5, 7), 16),
  ];
}

function srgbToLinear(channel: number): number {
  const n = channel / 255;
  return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
}

function linearToSrgbByte(linear: number): number {
  const c = Math.max(0, Math.min(1, linear));
  const encoded = c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
  return Math.max(0, Math.min(255, Math.round(encoded * 255)));
}

function hexToOklab(color: string): [number, number, number] {
  const [r, g, b] = rgb(color).map(srgbToLinear);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function oklabToHex(L: number, a: number, b: number, neutral: boolean): string {
  const clampedL = Math.max(0, Math.min(1, L));
  if (neutral) {
    const lin = clampedL ** 3;
    const byte = linearToSrgbByte(lin).toString(16).padStart(2, "0");
    return `#${byte}${byte}${byte}`;
  }
  const l_ = clampedL + 0.3963377774 * a + 0.2158037573 * b;
  const m_ = clampedL - 0.1055613458 * a - 0.0638541728 * b;
  const s_ = clampedL - 0.0894841775 * a - 1.291485548 * b;
  const l = l_ * l_ * l_;
  const m = m_ * m_ * m_;
  const s = s_ * s_ * s_;
  const r = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
  const g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
  const bl = -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s;
  return (
    "#" +
    [r, g, bl]
      .map((v) => linearToSrgbByte(v).toString(16).padStart(2, "0"))
      .join("")
  );
}

function isNeutralHex(color: string): boolean {
  const [r, g, b] = rgb(color);
  return r === g && g === b;
}

/** Perceptually uniform OKLab/OKLCH interpolation serialized to 6-digit hex. */
export function mix(a: string, b: string, ratio: number): string {
  const t = Math.max(0, Math.min(1, ratio));
  const [L1, a1, b1] = hexToOklab(a);
  const [L2, a2, b2] = hexToOklab(b);
  const neutral = isNeutralHex(a) && isNeutralHex(b);
  return oklabToHex(
    L1 + (L2 - L1) * t,
    a1 + (a2 - a1) * t,
    b1 + (b2 - b1) * t,
    neutral,
  );
}

/** Shift perceptual lightness while preserving (and gently retaining) hue/chroma. */
function shiftLightness(
  color: string,
  deltaL: number,
  chromaScale = 1,
): string {
  const [L, a, b] = hexToOklab(color);
  const neutral = isNeutralHex(color);
  const baseL = deltaL > 0 ? Math.max(L, 0.16) : L;
  return oklabToHex(
    baseL + deltaL,
    neutral ? 0 : a * chromaScale,
    neutral ? 0 : b * chromaScale,
    neutral,
  );
}

function luminance(color: string): number {
  const values = rgb(color).map(srgbToLinear);
  return values[0] * 0.2126 + values[1] * 0.7152 + values[2] * 0.0722;
}

export function contrastRatio(a: string, b: string): number {
  const l = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (l[0] + 0.05) / (l[1] + 0.05);
}

/** Worst-case text-to-surface contrast across canvas, sidebar, cards, inputs, and elevated overlays. */
export function minimumThemeContrast(theme: ThemeConfig): number {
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
  const texts = [
    tokens["--color-text"],
    tokens["--color-text-secondary"],
    tokens["--color-text-muted"],
  ];
  let worst = Number.POSITIVE_INFINITY;
  for (const text of texts) {
    for (const surface of surfaces) {
      worst = Math.min(worst, contrastRatio(text, surface));
    }
  }
  return worst;
}

function minContrastAgainst(color: string, against: string[]): number {
  let worst = Number.POSITIVE_INFINITY;
  for (const bg of against) {
    worst = Math.min(worst, contrastRatio(color, bg));
  }
  return worst;
}

/** Guarantee minimum WCAG contrast against reference surfaces via perceptual stepping. */
function ensureContrast(
  candidate: string,
  against: string[],
  targetFg: string,
  minRatio = 4.6,
): string {
  const candidateRatio = minContrastAgainst(candidate, against);
  if (candidateRatio >= minRatio) return candidate;

  for (let step = 1; step <= 20; step++) {
    const current = mix(candidate, targetFg, step * 0.05);
    if (minContrastAgainst(current, against) >= minRatio) return current;
  }

  const fgRatio = minContrastAgainst(targetFg, against);
  const fallbackMin = Math.min(4.55, minRatio);
  if (fgRatio >= fallbackMin) return targetFg;

  const pole =
    minContrastAgainst("#ffffff", against) >=
    minContrastAgainst("#000000", against)
      ? "#ffffff"
      : "#000000";

  let best = fgRatio >= candidateRatio ? targetFg : candidate;
  let bestRatio = Math.max(fgRatio, candidateRatio);
  for (let step = 1; step <= 20; step++) {
    const boosted = mix(targetFg, pole, step * 0.05);
    const ratio = minContrastAgainst(boosted, against);
    if (ratio >= fallbackMin) return boosted;
    if (ratio > bestRatio) {
      best = boosted;
      bestRatio = ratio;
    }
  }
  return best;
}

export function themeTokens(theme: ThemeConfig): Record<string, string> {
  const bg = theme.background;
  const fg = theme.foreground;
  const accent = theme.accent;
  const dark = luminance(bg) < 0.4;
  const scale = 0.65 + (theme.contrast / 100) * 0.7;
  const step = (n: number) => mix(bg, fg, n);
  const shell = dark
    ? shiftLightness(bg, -0.024 * scale, 0.96)
    : shiftLightness(bg, -0.025 * scale, 0.96);
  const sidebarBase = shell;
  const surface = dark
    ? shiftLightness(bg, 0.026 * scale, 0.72)
    : shiftLightness(bg, -0.012 * scale, 0.85);
  const card = dark
    ? shiftLightness(bg, 0.026 * scale, 0.72)
    : shiftLightness(bg, 0.032 * scale, 0.15);
  const elevated = dark
    ? shiftLightness(bg, 0.044 * scale, 0.72)
    : shiftLightness(bg, 0.036 * scale, 0.12);
  const input = dark
    ? shiftLightness(bg, -0.014 * scale, 0.88)
    : shiftLightness(bg, -0.018 * scale, 0.88);
  const composer = dark
    ? shiftLightness(bg, 0.032 * scale, 0.72)
    : shiftLightness(bg, 0.034 * scale, 0.12);
  const controlBg = dark ? fg + "0a" : shiftLightness(bg, 0.032 * scale, 0.15);

  const surfaces = [bg, sidebarBase, surface, card, elevated, input, composer];
  const textSecondary = ensureContrast(
    step(dark ? 0.72 : 0.74),
    surfaces,
    fg,
    6.2,
  );
  const textMuted = ensureContrast(
    step(dark ? 0.56 : 0.56),
    surfaces,
    fg,
    4.65,
  );
  const textFaint = ensureContrast(
    step(dark ? 0.36 : 0.36),
    surfaces,
    fg,
    2.55,
  );

  const borderSubtle = dark
    ? shiftLightness(bg, 0.055 * scale, 0.72)
    : shiftLightness(bg, -0.046 * scale, 0.72);
  const border = dark
    ? shiftLightness(bg, 0.09 * scale, 0.72)
    : shiftLightness(bg, -0.076 * scale, 0.72);
  const borderStrong = dark
    ? shiftLightness(bg, 0.125 * scale, 0.72)
    : shiftLightness(bg, -0.118 * scale, 0.72);
  const focusRing = dark
    ? shiftLightness(bg, 0.21 * scale, 0.72)
    : shiftLightness(bg, -0.24 * scale, 0.72);
  const composerFocusRing = mix(focusRing, accent, dark ? 0.34 : 0.32);
  const action = dark ? mix(fg, bg, 0.06) : fg;
  const actionHover = dark ? fg : mix(fg, bg, 0.14);
  const btnBg = dark ? shiftLightness(bg, 0.04 * scale, 0.72) : "#ffffff";
  const btnHover = dark
    ? shiftLightness(bg, 0.066 * scale, 0.72)
    : shiftLightness(bg, -0.02 * scale, 0.85);
  const btnElevated = dark ? shiftLightness(bg, 0.06 * scale, 0.72) : "#ffffff";
  const btnElevatedHover = dark
    ? shiftLightness(bg, 0.088 * scale, 0.72)
    : shiftLightness(bg, -0.024 * scale, 0.85);
  const brandSoftAlpha = dark ? 0x24 / 255 : 0x1c / 255;
  const accentRgb = rgb(accent);
  const brandSoftSurfaces = [bg, sidebarBase, surface, card, elevated].map(
    (s) => {
      const baseRgb = rgb(s);
      const r = Math.round(
        baseRgb[0] * (1 - brandSoftAlpha) + accentRgb[0] * brandSoftAlpha,
      );
      const g = Math.round(
        baseRgb[1] * (1 - brandSoftAlpha) + accentRgb[1] * brandSoftAlpha,
      );
      const b = Math.round(
        baseRgb[2] * (1 - brandSoftAlpha) + accentRgb[2] * brandSoftAlpha,
      );
      return (
        "#" + [r, g, b].map((v) => v.toString(16).padStart(2, "0")).join("")
      );
    },
  );
  const brandText = ensureContrast(accent, brandSoftSurfaces, fg, 4.65);

  return {
    "--color-shell": shell,
    "--color-canvas": bg,
    "--color-text": fg,
    "--color-sidebar": theme.translucentSidebar
      ? sidebarBase + "c7"
      : sidebarBase,
    "--color-surface": surface,
    "--color-card": card,
    "--color-elevated": elevated,
    "--color-well": fg + (dark ? "0b" : "08"),
    "--color-control-bg": controlBg,
    "--color-input": input,
    "--color-composer": composer,
    "--color-text-secondary": textSecondary,
    "--color-text-muted": textMuted,
    "--color-text-faint": textFaint,
    "--color-placeholder": textMuted,
    "--color-border-subtle": borderSubtle,
    "--color-border": border,
    "--color-border-strong": borderStrong,
    "--color-hover": fg + (dark ? "0c" : "09"),
    "--color-row-selected": fg + (dark ? "14" : "0f"),
    "--color-selected": fg + (dark ? "1b" : "14"),
    "--color-focus-background": fg + "20",
    "--color-focus-ring": focusRing,
    "--color-primary": accent,
    "--color-primary-hover": mix(accent, dark ? "#FFFFFF" : "#000000", 0.12),
    "--color-on-primary":
      contrastRatio(accent, "#FFFFFF") > contrastRatio(accent, "#121212")
        ? "#FFFFFF"
        : "#121212",
    "--color-brand": accent,
    "--color-brand-soft": accent + (dark ? "24" : "1c"),
    "--color-brand-text": brandText,
    "--color-action": action,
    "--color-action-hover": actionHover,
    "--color-on-action":
      contrastRatio(action, "#FFFFFF") > contrastRatio(action, "#141414")
        ? "#FFFFFF"
        : "#141414",
    "--color-btn-bg": btnBg,
    "--color-btn-hover": btnHover,
    "--color-btn-elevated": btnElevated,
    "--color-btn-elevated-hover": btnElevatedHover,
    "--color-btn-rim": dark ? "#ffffff12" : "#ffffffcc",
    "--color-danger-surface": dark ? "#dc35453d" : "#dc262617",
    "--color-danger-surface-hover": dark ? "#dc354557" : "#dc262626",
    "--color-danger-border": dark ? "#f0586075" : "#dc262652",
    "--color-danger-text": dark ? "#ff9497" : "#c92a2a",
    "--color-disabled-bg": step(0.065),
    "--color-disabled-text": textMuted,
    "--color-stop": step(dark ? 0.22 : 0.12),
    "--color-stop-hover": step(dark ? 0.3 : 0.18),
    "--color-on-stop": fg,
    "--color-code-keyword": dark ? "#CDA4D7" : "#6B3D83",
    "--color-code-string": dark ? "#C4C998" : "#526B20",
    "--color-code-number": dark ? "#A7C6BE" : "#256557",
    "--color-code-type": dark ? "#DFBC85" : "#805616",
    "--color-success": dark ? "#55C88A" : "#1E7A46",
    "--color-warning": dark ? "#E8B658" : "#946000",
    "--color-danger": dark ? "#F08888" : "#C03939",
    "--color-diff-add-bg": dark ? "#2EA0432E" : "#2DA44E21",
    "--color-diff-add-gutter-bg": dark ? "#2EA04352" : "#2DA44E3D",
    "--color-diff-add-gutter-fg": dark ? "#B4F1C2CC" : "#1A5C30CC",
    "--color-diff-add-sign": dark ? "#3FB950" : "#1A7F37",
    "--color-diff-del-bg": dark ? "#F851492B" : "#FA45491C",
    "--color-diff-del-gutter-bg": dark ? "#F8514952" : "#FA454938",
    "--color-diff-del-gutter-fg": dark ? "#FFBEBACC" : "#821B22CC",
    "--color-diff-del-sign": dark ? "#FF7B72" : "#CF222E",
    "--color-diff-hunk-bg": dark ? "#388BFD1F" : "#0969DA14",
    "--color-diff-hunk-gutter-bg": dark ? "#388BFD38" : "#0969DA29",
    "--color-unread": dark ? "#6EA4FF" : "#2563EB",
    "--color-backdrop": dark ? "#0000008c" : "#00000038",
    "--color-selection": accent + (dark ? "38" : "29"),
    "--shadow-island": dark
      ? `0 0 0 1px ${borderSubtle}, 0 6px 20px -6px rgba(0, 0, 0, 0.3)`
      : `0 0 0 1px ${borderSubtle}, 0 6px 20px -8px rgba(0, 0, 0, 0.055)`,
    "--shadow-well": `inset 0 0 0 1px ${border}`,
    "--shadow-card": dark
      ? `0 0 0 1px ${borderSubtle}, inset 0 1px 0 rgba(255, 255, 255, 0.03)`
      : `0 0 0 1px ${border}`,
    "--shadow-elevated": dark
      ? `0 0 0 1px ${border}, 0 4px 12px -2px rgba(0, 0, 0, 0.24)`
      : `0 0 0 1px ${border}, 0 4px 12px -4px rgba(0, 0, 0, 0.06)`,
    "--shadow-composer": dark
      ? `0 0 0 1px ${border}, inset 0 1px 0 rgba(255, 255, 255, 0.035), 0 6px 20px -6px rgba(0, 0, 0, 0.24)`
      : `0 0 0 1px ${border}, 0 6px 20px -8px rgba(0, 0, 0, 0.06)`,
    "--shadow-composer-focus": dark
      ? `0 0 0 1px ${composerFocusRing}, 0 0 0 1.5px ${accent}12, 0 0 8px 0 ${accent}14, inset 0 1px 0 rgba(255, 255, 255, 0.05), 0 10px 28px -6px rgba(0, 0, 0, 0.36)`
      : `0 0 0 1px ${composerFocusRing}, 0 0 0 1.5px ${accent}10, 0 0 8px 0 ${accent}0e, 0 10px 28px -8px rgba(0, 0, 0, 0.09)`,
    "--shadow-dialog": dark
      ? `0 20px 48px -12px rgba(0, 0, 0, 0.5), 0 0 0 1px ${border}`
      : `0 20px 48px -12px rgba(0, 0, 0, 0.14), 0 0 0 1px ${border}`,
    "--shadow-popover": dark
      ? `0 12px 32px -8px rgba(0, 0, 0, 0.42), 0 0 0 1px ${borderStrong}`
      : `0 12px 32px -8px rgba(0, 0, 0, 0.1), 0 0 0 1px ${border}`,
    "--focus-ring": `0 0 0 1px ${focusRing}`,
    "--focus-ring-inset": `inset 0 0 0 1px ${focusRing}`,
    "--font-ui": fonts[theme.uiFont],
    "--font-content":
      theme.contentFont === "inherit"
        ? fonts[theme.uiFont]
        : fonts[theme.contentFont],
    "--font-code": codeFonts[theme.codeFont],
    "--weight-ui": theme.uiWeight,
    "--weight-content": theme.contentWeight,
    "--weight-content-emphasis": theme.contentWeight === "400" ? "500" : "600",
    "--weight-code": theme.codeWeight,
  };
}
export function applyAppearance(
  settings: Appearance,
  systemDark: boolean,
): void {
  const kind = resolveTheme(settings.mode, systemDark);
  const root = document.documentElement;
  Object.entries(themeTokens(settings[kind])).forEach(([key, value]) =>
    root.style.setProperty(key, value),
  );
  root.style.colorScheme = kind;
  root.dataset.theme = kind;
  root.dataset.translucentSidebar = String(settings[kind].translucentSidebar);
  window.dispatchEvent(new Event(APPEARANCE_EVENT));
}
