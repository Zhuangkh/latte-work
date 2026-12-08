import type { ITheme } from "@xterm/xterm";
import { contrastRatio } from "./appearance";

const FALLBACK_DARK_ANSI = [
  "#8d94a2",
  "#f87171",
  "#4ade80",
  "#fbbf24",
  "#6ea1f7",
  "#c792ea",
  "#5eead4",
  "#d6dae2",
  "#a3aab8",
  "#fca5a5",
  "#86efac",
  "#fde047",
  "#93c5fd",
  "#e0b8ff",
  "#99f6e4",
  "#f3f4f6",
] as const;

const FALLBACK_LIGHT_ANSI = [
  "#1e293b",
  "#c81e1e",
  "#15803d",
  "#92400e",
  "#1d4ed8",
  "#7e22ce",
  "#0f766e",
  "#475569",
  "#4b5563",
  "#dc2626",
  "#16a34a",
  "#b45309",
  "#2563eb",
  "#9333ea",
  "#0d9488",
  "#64748b",
] as const;

const ANSI_NAMES = [
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const;

export function terminalTheme(styles: CSSStyleDeclaration): ITheme {
  const token = (name: string) => styles.getPropertyValue(name).trim();
  const background = token("--color-canvas");
  const dark =
    contrastRatio(background || "#121316", "#ffffff") >
    contrastRatio(background || "#121316", "#121316");
  const fallback = dark ? FALLBACK_DARK_ANSI : FALLBACK_LIGHT_ANSI;
  return {
    ...Object.fromEntries(
      ANSI_NAMES.map((name, i) => [
        name,
        token(`--color-ansi-${i}`) || fallback[i],
      ]),
    ),
    background,
    foreground: token("--color-text"),
    cursor: token("--color-text"),
    selectionBackground: token("--color-selection"),
  };
}
