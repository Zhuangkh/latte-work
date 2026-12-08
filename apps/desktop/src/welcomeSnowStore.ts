import { useEffect, useState, useSyncExternalStore } from "react";
import { APPEARANCE_EVENT, type ThemeKind } from "./appearance";
import {
  legacyStorageKey,
  readStorageItem,
  removeLegacyStorageItem,
  writeStorageItem,
} from "./storageMigration";

export type WelcomeEffectVisual =
  | "rime-snow"
  | "gentle-rain"
  | "aurora-veil"
  | "floating-motes"
  | "starlight-drift"
  | "sakura-drift";

export type WelcomeEffectStyle = "auto" | WelcomeEffectVisual;
export type WelcomeEffect = "none" | WelcomeEffectVisual;

export interface AmbientMotionSettings {
  enabled: boolean;
  style: WelcomeEffectStyle;
}

export const WELCOME_EFFECT_STYLE_OPTIONS: ReadonlyArray<{
  value: WelcomeEffectStyle;
  label: string;
}> = [
  { value: "auto", label: "自适应" },
  { value: "rime-snow", label: "雾凇飘雪" },
  { value: "gentle-rain", label: "细雨落檐" },
  { value: "aurora-veil", label: "静谧极光" },
  { value: "floating-motes", label: "浮光微萤" },
  { value: "starlight-drift", label: "深夜星轨" },
  { value: "sakura-drift", label: "落樱微风" },
];

export const WELCOME_EFFECT_VISUAL_OPTIONS: ReadonlyArray<{
  value: WelcomeEffectVisual;
  label: string;
}> = WELCOME_EFFECT_STYLE_OPTIONS.filter(
  (item): item is { value: WelcomeEffectVisual; label: string } =>
    item.value !== "auto",
);

const VALID_VISUALS = new Set<string>(
  WELCOME_EFFECT_VISUAL_OPTIONS.map((item) => item.value),
);
const VALID_STYLES = new Set<string>(
  WELCOME_EFFECT_STYLE_OPTIONS.map((item) => item.value),
);

export function isWelcomeEffectVisual(
  raw: unknown,
): raw is WelcomeEffectVisual {
  return typeof raw === "string" && VALID_VISUALS.has(raw);
}

export function isWelcomeEffectStyle(raw: unknown): raw is WelcomeEffectStyle {
  return typeof raw === "string" && VALID_STYLES.has(raw);
}

export function effectStyleLabel(style: WelcomeEffectStyle): string {
  return (
    WELCOME_EFFECT_STYLE_OPTIONS.find((item) => item.value === style)?.label ??
    "自适应"
  );
}

/**
 * Resolves the adaptive effect for the active light/dark polarity and local hour:
 * - Light daytime: morning/midday Sakura Drift -> afternoon Floating Motes
 * - Light at night (forced light): Gentle Rain
 * - Dark night: evening Starlight Drift -> late-night Aurora Veil
 * - Dark in daytime (forced dark): Rime Snow
 */
export function resolveAdaptiveEffect(
  themeKind: ThemeKind,
  hour: number = new Date().getHours(),
): WelcomeEffectVisual {
  if (themeKind === "light") {
    if (hour >= 6 && hour < 14) return "sakura-drift";
    if (hour >= 14 && hour < 19) return "floating-motes";
    return "gentle-rain";
  }
  if (hour >= 19 || hour < 2) return "starlight-drift";
  if (hour >= 2 && hour < 6) return "aurora-veil";
  return "rime-snow";
}

export function resolveWelcomeEffectVisual(
  style: WelcomeEffectStyle,
  themeKind: ThemeKind,
  hour?: number,
): WelcomeEffectVisual {
  return style === "auto" ? resolveAdaptiveEffect(themeKind, hour) : style;
}

export const AMBIENT_MOTION_KEY = "continue.ambient-motion.v2";
export const WELCOME_EFFECT_KEY = "continue.welcome-effect.v1";
const LEGACY_WELCOME_SNOW_KEY = "continue.welcome-snow.v1";

const DEFAULT_SETTINGS: AmbientMotionSettings = {
  enabled: true,
  style: "auto",
};

const listeners = new Set<() => void>();
let fallbackSettings: AmbientMotionSettings | null = null;
let cachedSnapshot: AmbientMotionSettings = DEFAULT_SETTINGS;

function syncDocumentAmbientMotion(enabled: boolean) {
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.dataset.ambientMotion = enabled ? "on" : "off";
  }
}

function setSnapshot(next: AmbientMotionSettings): AmbientMotionSettings {
  syncDocumentAmbientMotion(next.enabled);
  if (
    cachedSnapshot.enabled === next.enabled &&
    cachedSnapshot.style === next.style
  ) {
    return cachedSnapshot;
  }
  cachedSnapshot = next;
  return cachedSnapshot;
}

function notify() {
  listeners.forEach((listener) => listener());
}

function parseStoredSettings(raw: string): AmbientMotionSettings | null {
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (
      typeof parsed === "object" &&
      parsed !== null &&
      typeof (parsed as { enabled?: unknown }).enabled === "boolean" &&
      isWelcomeEffectStyle((parsed as { style?: unknown }).style)
    ) {
      return {
        enabled: (parsed as { enabled: boolean }).enabled,
        style: (parsed as { style: WelcomeEffectStyle }).style,
      };
    }
    return null;
  } catch {
    return null;
  }
}

export function readAmbientMotion(): AmbientMotionSettings {
  if (fallbackSettings !== null) {
    return setSnapshot(fallbackSettings);
  }
  try {
    const rawV2 = readStorageItem(AMBIENT_MOTION_KEY);
    if (rawV2 !== null) {
      const parsed = parseStoredSettings(rawV2);
      if (parsed) {
        return setSnapshot(parsed);
      }
    }
    const rawV1 = readStorageItem(WELCOME_EFFECT_KEY);
    if (rawV1 === "none") {
      return setSnapshot({ enabled: false, style: "auto" });
    }
    if (isWelcomeEffectVisual(rawV1)) {
      return setSnapshot({ enabled: true, style: rawV1 });
    }
    const legacy = readStorageItem(LEGACY_WELCOME_SNOW_KEY);
    if (legacy === "false") {
      return setSnapshot({ enabled: false, style: "auto" });
    }
    if (legacy === "true") {
      return setSnapshot({ enabled: true, style: "rime-snow" });
    }
    return setSnapshot(DEFAULT_SETTINGS);
  } catch {
    return setSnapshot(DEFAULT_SETTINGS);
  }
}

export function saveAmbientMotion(next: AmbientMotionSettings): string {
  const normalized: AmbientMotionSettings = {
    enabled: next.enabled,
    style: next.style,
  };
  fallbackSettings = normalized;
  setSnapshot(normalized);
  try {
    writeStorageItem(AMBIENT_MOTION_KEY, JSON.stringify(normalized));
    localStorage.removeItem(WELCOME_EFFECT_KEY);
    removeLegacyStorageItem(WELCOME_EFFECT_KEY);
    localStorage.removeItem(LEGACY_WELCOME_SNOW_KEY);
    removeLegacyStorageItem(LEGACY_WELCOME_SNOW_KEY);
    fallbackSettings = null;
    notify();
    return "";
  } catch {
    notify();
    return "动效设置已应用，但无法保存到本机。重启后可能丢失。";
  }
}

export function setAmbientMotionEnabled(enabled: boolean): string {
  const current = readAmbientMotion();
  return saveAmbientMotion({ enabled, style: current.style });
}

export function setAmbientMotionStyle(style: WelcomeEffectStyle): string {
  const current = readAmbientMotion();
  return saveAmbientMotion({ enabled: current.enabled, style });
}

export function useAmbientMotion(): AmbientMotionSettings {
  return useSyncExternalStore((listener) => {
    listeners.add(listener);
    const onStorage = (event: StorageEvent) => {
      if (
        event.key === null ||
        event.key === AMBIENT_MOTION_KEY ||
        event.key === legacyStorageKey(AMBIENT_MOTION_KEY) ||
        event.key === WELCOME_EFFECT_KEY ||
        event.key === legacyStorageKey(WELCOME_EFFECT_KEY) ||
        event.key === LEGACY_WELCOME_SNOW_KEY ||
        event.key === legacyStorageKey(LEGACY_WELCOME_SNOW_KEY)
      ) {
        fallbackSettings = null;
        listener();
      }
    };
    window.addEventListener("storage", onStorage);
    return () => {
      listeners.delete(listener);
      window.removeEventListener("storage", onStorage);
    };
  }, readAmbientMotion);
}

function readDocumentThemeKind(): ThemeKind {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

export function useResolvedAmbientMotion(explicitThemeKind?: ThemeKind): {
  enabled: boolean;
  style: WelcomeEffectStyle;
  resolved: WelcomeEffectVisual;
  activeEffect: WelcomeEffect;
} {
  const motion = useAmbientMotion();
  const [docThemeKind, setDocThemeKind] = useState<ThemeKind>(
    readDocumentThemeKind,
  );
  const [hour, setHour] = useState<number>(() => new Date().getHours());

  useEffect(() => {
    if (explicitThemeKind) return;
    const syncTheme = () => setDocThemeKind(readDocumentThemeKind());
    syncTheme();
    window.addEventListener(APPEARANCE_EVENT, syncTheme);
    return () => window.removeEventListener(APPEARANCE_EVENT, syncTheme);
  }, [explicitThemeKind]);

  useEffect(() => {
    if (motion.style !== "auto") return;
    const syncHour = () => setHour(new Date().getHours());
    syncHour();
    const timer = window.setInterval(syncHour, 15 * 60 * 1000);
    return () => window.clearInterval(timer);
  }, [motion.style]);

  const themeKind = explicitThemeKind ?? docThemeKind;
  const resolved = resolveWelcomeEffectVisual(motion.style, themeKind, hour);
  return {
    enabled: motion.enabled,
    style: motion.style,
    resolved,
    activeEffect: motion.enabled ? resolved : "none",
  };
}
