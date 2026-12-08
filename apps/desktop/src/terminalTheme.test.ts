// @vitest-environment jsdom
import { expect, it } from "vitest";
import {
  contrastRatio,
  defaultAppearance,
  presets,
  themeTokens,
} from "./appearance";
import { terminalTheme } from "./terminalTheme";

it.each(["light", "dark"] as const)(
  "keeps ANSI normal and bright colors readable and preset-aligned across all 12 %s themes",
  (mode) => {
    const seenRedByPreset = new Set<string>();
    for (const preset of Object.values(presets[mode])) {
      const theme = { ...defaultAppearance()[mode], ...preset };
      const tokens = themeTokens(theme);
      const element = document.createElement("div");
      Object.entries(tokens).forEach(([key, value]) =>
        element.style.setProperty(key, value),
      );
      const palette = terminalTheme(element.style);
      const colors = Object.entries(palette).filter(
        ([key]) =>
          ![
            "background",
            "foreground",
            "cursor",
            "selectionBackground",
          ].includes(key),
      );
      expect(colors).toHaveLength(16);
      for (const [, color] of colors) {
        expect(
          contrastRatio(color as string, theme.background),
        ).toBeGreaterThanOrEqual(4.5);
        expect(
          contrastRatio(color as string, tokens["--color-input"]),
        ).toBeGreaterThanOrEqual(4.5);
      }
      if (typeof palette.red === "string") {
        seenRedByPreset.add(palette.red.toUpperCase());
      }
      expect(tokens["--color-hover"]).not.toBe(tokens["--color-selected"]);
      expect(
        contrastRatio(
          tokens["--color-placeholder"],
          tokens["--color-composer"],
        ),
      ).toBeGreaterThanOrEqual(4.5);
    }
    // Presets drive distinct theme-authentic ANSI palettes instead of one static array.
    expect(seenRedByPreset.size).toBeGreaterThan(4);
  },
);

it("preserves canonical Solarized ANSI slot semantics (monotone base01/base00/base0/base1 + orange/violet)", () => {
  const parseRgb = (hex: string) => [
    parseInt(hex.slice(1, 3), 16),
    parseInt(hex.slice(3, 5), 16),
    parseInt(hex.slice(5, 7), 16),
  ];

  for (const mode of ["dark", "light"] as const) {
    const theme = { ...defaultAppearance()[mode], ...presets[mode].Solarized };
    const tokens = themeTokens(theme);

    // ANSI 10 (base01), 11 (base00), 12 (base0), 14 (base1) remain cool blue-gray monotone slots rather than green/yellow/blue/cyan.
    for (const slot of [10, 11, 12, 14]) {
      const [r, g, b] = parseRgb(tokens[`--color-ansi-${slot}`]);
      expect(b).toBeGreaterThanOrEqual(g);
      expect(g).toBeGreaterThan(r);
      expect(b - r).toBeLessThanOrEqual(40);
    }

    // ANSI 9 is Solarized orange (R > G > B), distinct from ANSI 1 red.
    const [r9, g9, b9] = parseRgb(tokens["--color-ansi-9"]);
    expect(r9).toBeGreaterThan(g9);
    expect(g9).toBeGreaterThan(b9);

    // ANSI 13 is Solarized violet (B > R and B > G), distinct from ANSI 5 magenta (R > B).
    const [r5, , b5] = parseRgb(tokens["--color-ansi-5"]);
    const [r13, g13, b13] = parseRgb(tokens["--color-ansi-13"]);
    expect(r5).toBeGreaterThan(b5);
    expect(b13).toBeGreaterThan(r13);
    expect(b13).toBeGreaterThan(g13);
  }
});
