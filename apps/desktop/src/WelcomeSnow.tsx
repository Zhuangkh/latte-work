import { X } from "lucide-react";
import { useEffect, useId, useRef, type RefObject } from "react";
import { APPEARANCE_EVENT } from "./appearance";
import { FloatingPill } from "./ui";
import type { WelcomeEffect } from "./welcomeSnowStore";

export const WELCOME_SNOW_FLAKE_COUNT = 30;
const RAIN_DROP_COUNT = 34;
const MOTE_COUNT = 28;
const STAR_COUNT = 36;
const SAKURA_PETAL_COUNT = 18;
const FRAME_INTERVAL_MS = 1000 / 30;
const EXIT_FADE_MS = 580;

type ActiveWelcomeEffect = Exclude<WelcomeEffect, "none">;
type Rgb = [number, number, number];

interface Flake {
  tier: 0 | 1 | 2;
  x: number;
  y: number;
  radius: number;
  speedY: number;
  baseAlpha: number;
  swayAmp: number;
  swayFreq: number;
  phase: number;
  drift: number;
}

interface Glint {
  x: number;
  y: number;
  life: number;
  maxLife: number;
  r: number;
}

interface RainDrop {
  tier: 0 | 1;
  x: number;
  y: number;
  length: number;
  speedY: number;
  slant: number;
  width: number;
  baseAlpha: number;
}

interface RainRipple {
  x: number;
  y: number;
  life: number;
  maxLife: number;
  maxRx: number;
  maxRy: number;
}

interface RainSplash {
  x: number;
  y: number;
  vx: number;
  vy: number;
  life: number;
  maxLife: number;
  r: number;
}

interface Mote {
  tier: 0 | 1;
  x: number;
  y: number;
  radius: number;
  speedY: number;
  baseAlpha: number;
  swayAmp: number;
  swayFreq: number;
  pulseFreq: number;
  phase: number;
  pulsePhase: number;
  warmth: number;
}

interface Star {
  x: number;
  y: number;
  radius: number;
  baseAlpha: number;
  twinkleFreq: number;
  phase: number;
  cross: boolean;
  tint: number;
}

interface ShootingStar {
  x: number;
  y: number;
  vx: number;
  vy: number;
  length: number;
  life: number;
  maxLife: number;
}

interface SakuraPetal {
  tier: 0 | 1;
  x: number;
  y: number;
  size: number;
  speedX: number;
  speedY: number;
  swayAmp: number;
  swayFreq: number;
  angle: number;
  spin: number;
  tumblePhase: number;
  tumbleFreq: number;
  baseAlpha: number;
  shade: number;
}

interface EffectPalette {
  isLight: boolean;
  alphaScale: number;
  flakeCore: string;
  flakeTint: string;
  glint: string;
  rainTip: string;
  rainMid: string;
  auroraA: string;
  auroraB: string;
  auroraC: string;
  moteCool: string;
  moteWarm: string;
  moteCore: string;
  starCore: string;
  starTint: string;
  sakuraLight: string;
  sakuraMid: string;
  sakuraCore: string;
}

function parseHexRgb(raw: string): Rgb | null {
  const clean = raw.trim();
  if (!/^#[\da-f]{6}$/i.test(clean)) return null;
  return [
    parseInt(clean.slice(1, 3), 16),
    parseInt(clean.slice(3, 5), 16),
    parseInt(clean.slice(5, 7), 16),
  ];
}

function rgbString(rgb: Rgb): string {
  return `${Math.round(rgb[0])}, ${Math.round(rgb[1])}, ${Math.round(rgb[2])}`;
}

function mixRgb(a: Rgb, b: Rgb, t: number): Rgb {
  return [
    a[0] + (b[0] - a[0]) * t,
    a[1] + (b[1] - a[1]) * t,
    a[2] + (b[2] - a[2]) * t,
  ];
}

function blendRgb(a: Rgb, b: Rgb, t: number): string {
  return rgbString(mixRgb(a, b, t));
}

function shiftRgbHue(rgb: Rgb, degrees: number): Rgb {
  const r = rgb[0] / 255;
  const g = rgb[1] / 255;
  const b = rgb[2] / 255;
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const l = (max + min) / 2;
  const d = max - min;
  if (d < 1e-4) return rgb;
  const s = d / (1 - Math.abs(2 * l - 1));
  let h = 0;
  if (max === r) h = ((g - b) / d + (g < b ? 6 : 0)) / 6;
  else if (max === g) h = ((b - r) / d + 2) / 6;
  else h = ((r - g) / d + 4) / 6;
  const nh = (((h * 360 + degrees) % 360) + 360) % 360;
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((nh / 60) % 2) - 1));
  const m = l - c / 2;
  let rp = 0;
  let gp = 0;
  let bp = 0;
  if (nh < 60) [rp, gp, bp] = [c, x, 0];
  else if (nh < 120) [rp, gp, bp] = [x, c, 0];
  else if (nh < 180) [rp, gp, bp] = [0, c, x];
  else if (nh < 240) [rp, gp, bp] = [0, x, c];
  else if (nh < 300) [rp, gp, bp] = [x, 0, c];
  else [rp, gp, bp] = [c, 0, x];
  return [(rp + m) * 255, (gp + m) * 255, (bp + m) * 255];
}

function resolveEffectPalette(): EffectPalette {
  const root = document.documentElement;
  const isLight = root.dataset.theme === "light";
  const primaryHex = getComputedStyle(root).getPropertyValue("--color-primary");
  const primary: Rgb =
    parseHexRgb(primaryHex) ?? (isLight ? [43, 92, 217] : [124, 166, 242]);
  const primaryShiftCool = shiftRgbHue(primary, -30);
  const primaryShiftWarm = shiftRgbHue(primary, 34);

  if (isLight) {
    const warmAmber: Rgb = [196, 118, 22];
    const warmCore: Rgb = [172, 92, 14];
    const sakuraLight: Rgb = [236, 142, 172];
    const sakuraMid: Rgb = [214, 94, 132];
    const sakuraDeep: Rgb = [184, 62, 102];
    return {
      isLight: true,
      alphaScale: 1.0,
      flakeCore: blendRgb(primary, [46, 72, 118], 0.28),
      flakeTint: blendRgb(primary, [118, 146, 192], 0.35),
      glint: blendRgb(primary, [38, 62, 108], 0.2),
      rainTip: blendRgb(primary, [34, 52, 82], 0.45),
      rainMid: blendRgb(primary, [86, 108, 144], 0.4),
      auroraA: blendRgb(primary, [28, 42, 74], 0.14),
      auroraB: blendRgb(primaryShiftCool, [28, 48, 78], 0.16),
      auroraC: blendRgb(primaryShiftWarm, [48, 34, 68], 0.16),
      moteCool: blendRgb(primary, [38, 62, 112], 0.24),
      moteWarm: blendRgb(warmAmber, primary, 0.22),
      moteCore: blendRgb(warmCore, primary, 0.15),
      starCore: blendRgb(primary, [22, 36, 68], 0.48),
      starTint: blendRgb(primary, [74, 98, 146], 0.36),
      sakuraLight: blendRgb(sakuraLight, primary, 0.08),
      sakuraMid: blendRgb(sakuraMid, primary, 0.1),
      sakuraCore: blendRgb(sakuraDeep, primary, 0.1),
    };
  }

  const iceWhite: Rgb = [245, 250, 255];
  const warmGold: Rgb = [255, 222, 162];
  const sakuraTint: Rgb = [248, 206, 220];
  const sakuraBlush: Rgb = [232, 162, 186];
  return {
    isLight: false,
    alphaScale: 1.0,
    flakeCore: blendRgb(iceWhite, primary, 0.08),
    flakeTint: blendRgb(iceWhite, primary, 0.46),
    glint: blendRgb(iceWhite, primary, 0.2),
    rainTip: blendRgb(iceWhite, primary, 0.24),
    rainMid: blendRgb(primary, iceWhite, 0.42),
    auroraA: rgbString(primary),
    auroraB: blendRgb(primaryShiftCool, iceWhite, 0.18),
    auroraC: blendRgb(primaryShiftWarm, iceWhite, 0.14),
    moteCool: blendRgb(primary, iceWhite, 0.34),
    moteWarm: blendRgb(warmGold, primary, 0.24),
    moteCore: blendRgb(iceWhite, warmGold, 0.35),
    starCore: blendRgb(iceWhite, primary, 0.12),
    starTint: blendRgb(primary, iceWhite, 0.42),
    sakuraLight: blendRgb([255, 238, 244], sakuraTint, 0.45),
    sakuraMid: blendRgb(sakuraTint, primary, 0.18),
    sakuraCore: blendRgb(sakuraBlush, primary, 0.22),
  };
}

function prefersReducedMotion(): boolean {
  if (typeof window.matchMedia !== "function") return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function getCanvas2dContext(
  canvas: HTMLCanvasElement,
): CanvasRenderingContext2D | null {
  if (typeof canvas.getContext !== "function") return null;
  const isJsdom =
    typeof navigator !== "undefined" && /jsdom/i.test(navigator.userAgent);
  if (isJsdom && !("mock" in canvas.getContext)) return null;
  return canvas.getContext("2d");
}

/**
 * Calm theme-adaptive welcome effects confined to the blank New Task stage.
 * Automatically halts `requestAnimationFrame` when inactive, hidden, obscured by Settings,
 * or under OS reduced-motion preferences so active coding sessions incur zero CPU/GPU cost.
 */
export function WelcomeSnowStage({
  spotlightActive,
  effect,
  effectActive,
  instantExit = false,
  paused = false,
  stageRef,
  onHide,
}: {
  spotlightActive: boolean;
  effect: WelcomeEffect;
  effectActive: boolean;
  instantExit?: boolean;
  paused?: boolean;
  stageRef: RefObject<HTMLElement | null>;
  onHide: () => void;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const activeRef = useRef(effectActive);
  const pausedRef = useRef(paused);
  const activeEffectRef = useRef<ActiveWelcomeEffect>(
    effect === "none" ? "rime-snow" : effect,
  );
  activeRef.current = effectActive;
  pausedRef.current = paused;
  if (effect !== "none") {
    activeEffectRef.current = effect;
  }

  useEffect(() => {
    const canvas = canvasRef.current;
    const stage = stageRef.current;
    if (!canvas || !stage) return;
    const ctx = getCanvas2dContext(canvas);
    if (!ctx) return;

    let width = 0;
    let height = 0;
    let dpr = 1;
    let palette = resolveEffectPalette();
    let rafId: number | null = null;
    let resumeRafId: number | null = null;
    let exitTimer: ReturnType<typeof setTimeout> | null = null;
    let fadingOut = false;
    let observingResize = false;
    let lastFrameTime = 0;
    let lastSimTime = 0;
    let composerBounds = { left: 0, right: 0, top: 0 };
    let heroBounds = { cx: 0, cy: 0, rx: 180, ry: 56 };

    // Per-effect simulation state (lazily populated for the active effect only)
    let initializedEffect: ActiveWelcomeEffect | null = null;
    let flakes: Flake[] = [];
    let glints: Glint[] = [];
    let rainDrops: RainDrop[] = [];
    let rainRipples: RainRipple[] = [];
    let rainSplashes: RainSplash[] = [];
    let motes: Mote[] = [];
    let stars: Star[] = [];
    let shootingStar: ShootingStar | null = null;
    let nextShootAt = 0;
    let petals: SakuraPetal[] = [];
    let petalGlints: Glint[] = [];

    function resetAllSimulations() {
      initializedEffect = null;
      flakes = [];
      glints = [];
      rainDrops = [];
      rainRipples = [];
      rainSplashes = [];
      motes = [];
      stars = [];
      shootingStar = null;
      nextShootAt = 0;
      petals = [];
      petalGlints = [];
    }

    function sampleSpotlightX(spreadRatio = 0.88, maxSpan = 860): number {
      const u = (Math.random() + Math.random() + Math.random()) / 3;
      const span = Math.min(width * spreadRatio, maxSpan);
      return width * 0.5 + (u - 0.5) * span;
    }

    function getLandY(): number {
      return composerBounds.top > 40 ? composerBounds.top - 2 : height - 92;
    }

    function computeHorizFade(x: number, factor = 0.85): number {
      const normX = (x - width * 0.5) / Math.max(220, width * 0.44);
      return Math.max(0, 1 - normX * normX * factor);
    }

    function computeHeroShield(x: number, y: number, floor = 0.28): number {
      const dxHero = (x - heroBounds.cx) / heroBounds.rx;
      const dyHero = (y - heroBounds.cy) / heroBounds.ry;
      const heroDistSq = dxHero * dxHero + dyHero * dyHero;
      return heroDistSq < 1 ? floor + (1 - floor) * heroDistSq : 1;
    }

    function createFlake(initialSpread: boolean): Flake {
      const roll = Math.random();
      let tier: 0 | 1 | 2 = 0;
      let radius = 0.85 + Math.random() * 0.45;
      let speedY = 11 + Math.random() * 6;
      let baseAlpha = 0.22 + Math.random() * 0.16;
      let swayAmp = 4 + Math.random() * 5;

      if (roll > 0.84) {
        tier = 2;
        radius = 2.0 + Math.random() * 0.95;
        speedY = 24 + Math.random() * 9;
        baseAlpha = 0.44 + Math.random() * 0.2;
        swayAmp = 9 + Math.random() * 8;
      } else if (roll > 0.42) {
        tier = 1;
        radius = 1.25 + Math.random() * 0.65;
        speedY = 16 + Math.random() * 8;
        baseAlpha = 0.34 + Math.random() * 0.2;
        swayAmp = 6 + Math.random() * 7;
      }

      const maxY = Math.max(120, composerBounds.top || height * 0.82);
      return {
        tier,
        x: sampleSpotlightX(),
        y: initialSpread ? Math.random() * maxY : -8 - Math.random() * 36,
        radius,
        speedY,
        baseAlpha,
        swayAmp,
        swayFreq: 0.45 + Math.random() * 0.65,
        phase: Math.random() * Math.PI * 2,
        drift: (Math.random() - 0.5) * 3.5,
      };
    }

    function createRainDrop(initialSpread: boolean): RainDrop {
      const near = Math.random() > 0.54;
      const maxY = Math.max(120, composerBounds.top || height * 0.84);
      const length = near ? 19 + Math.random() * 11 : 11 + Math.random() * 7;
      return {
        tier: near ? 1 : 0,
        x: sampleSpotlightX(0.94, 920) + (initialSpread ? 0 : 48),
        y: initialSpread ? Math.random() * maxY : -length - Math.random() * 90,
        length,
        speedY: near ? 240 + Math.random() * 85 : 160 + Math.random() * 60,
        slant: 0.155 + Math.random() * 0.035,
        width: near ? 0.95 : 0.68,
        baseAlpha: near
          ? 0.19 + Math.random() * 0.11
          : 0.1 + Math.random() * 0.08,
      };
    }

    function createMote(initialSpread: boolean): Mote {
      const near = Math.random() > 0.68;
      const landY = getLandY();
      const ceiling = Math.max(40, landY * 0.12);
      return {
        tier: near ? 1 : 0,
        x: sampleSpotlightX(0.86, 820),
        y: initialSpread
          ? ceiling + Math.random() * Math.max(80, landY - ceiling + 18)
          : landY + 10 + Math.random() * 36,
        radius: near ? 1.7 + Math.random() * 1.1 : 0.9 + Math.random() * 0.65,
        speedY: near ? -(11 + Math.random() * 7) : -(6.5 + Math.random() * 5),
        baseAlpha: near
          ? 0.34 + Math.random() * 0.2
          : 0.2 + Math.random() * 0.16,
        swayAmp: near ? 10 + Math.random() * 10 : 6 + Math.random() * 7,
        swayFreq: 0.32 + Math.random() * 0.42,
        pulseFreq: 0.75 + Math.random() * 0.9,
        phase: Math.random() * Math.PI * 2,
        pulsePhase: Math.random() * Math.PI * 2,
        warmth: Math.random(),
      };
    }

    function createStar(index: number): Star {
      const landY = getLandY();
      const bright = index < 6;
      return {
        x: sampleSpotlightX(0.94, 960),
        y: 16 + Math.pow(Math.random(), 1.18) * Math.max(90, landY - 24),
        radius: bright
          ? 1.05 + Math.random() * 0.35
          : 0.55 + Math.random() * 0.5,
        baseAlpha: bright
          ? 0.44 + Math.random() * 0.2
          : 0.16 + Math.random() * 0.22,
        twinkleFreq: 0.5 + Math.random() * 1.05,
        phase: Math.random() * Math.PI * 2,
        cross: bright,
        tint: Math.random(),
      };
    }

    function createSakuraPetal(initialSpread: boolean): SakuraPetal {
      const near = Math.random() > 0.6;
      const maxY = Math.max(120, composerBounds.top || height * 0.84);
      const fromTop = initialSpread || Math.random() > 0.25;
      return {
        tier: near ? 1 : 0,
        x: initialSpread
          ? sampleSpotlightX(0.92, 920)
          : fromTop
            ? sampleSpotlightX(0.9, 860) - 90
            : Math.max(20, width * 0.5 - Math.min(width * 0.45, 440)),
        y: initialSpread
          ? Math.random() * maxY
          : fromTop
            ? -12 - Math.random() * 32
            : Math.random() * maxY * 0.45,
        size: near ? 5.6 + Math.random() * 2.4 : 3.8 + Math.random() * 1.6,
        speedX: near ? 13 + Math.random() * 9 : 8 + Math.random() * 6,
        speedY: near ? 17 + Math.random() * 9 : 11 + Math.random() * 6,
        swayAmp: near ? 12 + Math.random() * 10 : 7 + Math.random() * 7,
        swayFreq: 0.55 + Math.random() * 0.55,
        angle: Math.random() * Math.PI * 2,
        spin: (Math.random() - 0.5) * 1.15,
        tumblePhase: Math.random() * Math.PI * 2,
        tumbleFreq: 0.9 + Math.random() * 1.05,
        baseAlpha: near
          ? 0.34 + Math.random() * 0.18
          : 0.2 + Math.random() * 0.14,
        shade: Math.random(),
      };
    }

    function ensureSimulation(kind: ActiveWelcomeEffect, now: number) {
      if (width <= 1 || height <= 1) return;
      if (initializedEffect === kind) return;
      resetAllSimulations();
      initializedEffect = kind;
      if (kind === "rime-snow") {
        flakes = Array.from({ length: WELCOME_SNOW_FLAKE_COUNT }, () =>
          createFlake(true),
        );
      } else if (kind === "gentle-rain") {
        rainDrops = Array.from({ length: RAIN_DROP_COUNT }, () =>
          createRainDrop(true),
        );
      } else if (kind === "floating-motes") {
        motes = Array.from({ length: MOTE_COUNT }, () => createMote(true));
      } else if (kind === "starlight-drift") {
        stars = Array.from({ length: STAR_COUNT }, (_, i) => createStar(i));
        nextShootAt = now + 2600 + Math.random() * 3400;
      } else if (kind === "sakura-drift") {
        petals = Array.from({ length: SAKURA_PETAL_COUNT }, () =>
          createSakuraPetal(true),
        );
      }
    }

    function releaseCanvas() {
      if (!canvas) return;
      if (canvas.width !== 0) canvas.width = 0;
      if (canvas.height !== 0) canvas.height = 0;
      width = 0;
      height = 0;
    }

    function cancelPendingResume() {
      if (resumeRafId !== null) {
        if (typeof cancelAnimationFrame === "function") {
          cancelAnimationFrame(resumeRafId);
        }
        resumeRafId = null;
      }
    }

    function syncMetrics() {
      if (!canvas || !stage || !ctx) return;
      if (!activeRef.current && !fadingOut) return;
      const rect = canvas.getBoundingClientRect();
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      width = Math.max(0, rect.width);
      height = Math.max(0, rect.height);
      if (width <= 1 || height <= 1) return;

      const targetW = Math.round(width * dpr);
      const targetH = Math.round(height * dpr);
      if (canvas.width !== targetW || canvas.height !== targetH) {
        canvas.width = targetW;
        canvas.height = targetH;
      }
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

      const composer = stage.querySelector<HTMLElement>(".composer");
      if (composer) {
        const compRect = composer.getBoundingClientRect();
        composerBounds = {
          left: compRect.left - rect.left + 12,
          right: compRect.right - rect.left - 12,
          top: compRect.top - rect.top,
        };
      }

      const h1 = stage.querySelector<HTMLElement>(".welcome h1");
      if (h1) {
        const hRect = h1.getBoundingClientRect();
        if (hRect.width > 0) {
          heroBounds = {
            cx: (hRect.left + hRect.right) / 2 - rect.left,
            cy: (hRect.top + hRect.bottom) / 2 - rect.top + 14,
            rx: Math.max(150, hRect.width * 0.9),
            ry: 62,
          };
        }
      }
    }

    function stopLoop(releaseBackingStore: boolean) {
      cancelPendingResume();
      if (rafId !== null) {
        if (typeof cancelAnimationFrame === "function") {
          cancelAnimationFrame(rafId);
        }
        rafId = null;
      }
      if (releaseBackingStore) {
        releaseCanvas();
      } else if (ctx && width > 0 && height > 0) {
        ctx.clearRect(0, 0, width, height);
      }
    }

    function renderSnow(c: CanvasRenderingContext2D, dt: number, tSec: number) {
      const landY = getLandY();
      for (let i = 0; i < flakes.length; i++) {
        const f = flakes[i];
        f.y += f.speedY * dt;
        f.x += f.drift * dt;
        const drawX = f.x + Math.sin(tSec * f.swayFreq + f.phase) * f.swayAmp;

        const topFade = Math.min(1, Math.max(0, (f.y + 6) / 48));
        const horizFade = computeHorizFade(drawX);
        const heroShield = computeHeroShield(drawX, f.y);

        const overComposer =
          drawX >= composerBounds.left && drawX <= composerBounds.right;
        const terminalY = overComposer ? landY : landY + 26;
        const distToEnd = terminalY - f.y;
        const bottomFade = Math.min(
          1,
          Math.max(0, distToEnd / (overComposer ? 22 : 54)),
        );

        const alpha = Math.min(
          0.84,
          f.baseAlpha *
            (palette.isLight ? 1.48 : 1) *
            palette.alphaScale *
            topFade *
            horizFade *
            heroShield *
            bottomFade,
        );
        const radius = f.radius + (palette.isLight ? 0.3 : 0);

        if (alpha > 0.015) {
          if (f.tier === 2) {
            const grad = c.createRadialGradient(
              drawX,
              f.y,
              0,
              drawX,
              f.y,
              radius * 1.65,
            );
            grad.addColorStop(
              0,
              `rgba(${palette.flakeCore}, ${alpha.toFixed(3)})`,
            );
            grad.addColorStop(
              0.55,
              `rgba(${palette.flakeTint}, ${(alpha * (palette.isLight ? 0.62 : 0.48)).toFixed(3)})`,
            );
            grad.addColorStop(1, `rgba(${palette.flakeTint}, 0)`);
            c.fillStyle = grad;
            c.beginPath();
            c.arc(drawX, f.y, radius * 1.65, 0, Math.PI * 2);
            c.fill();
          } else {
            const rgb = f.tier === 0 ? palette.flakeTint : palette.flakeCore;
            c.fillStyle = `rgba(${rgb}, ${alpha.toFixed(3)})`;
            c.beginPath();
            c.arc(drawX, f.y, radius, 0, Math.PI * 2);
            c.fill();
          }
        }

        if (f.y >= terminalY) {
          if (
            overComposer &&
            activeRef.current &&
            f.tier >= 1 &&
            glints.length < 8 &&
            Math.random() < 0.45
          ) {
            glints.push({
              x: drawX,
              y: landY + 0.5,
              life: 0,
              maxLife: 0.75 + Math.random() * 0.45,
              r: 1.2 + Math.random() * 0.9,
            });
          }
          flakes[i] = createFlake(false);
        }
      }

      for (let g = glints.length - 1; g >= 0; g--) {
        const item = glints[g];
        item.life += dt;
        if (item.life >= item.maxLife) {
          glints.splice(g, 1);
          continue;
        }
        const p = item.life / item.maxLife;
        const gAlpha =
          Math.sin(p * Math.PI) *
          (palette.isLight ? 0.72 : 0.55) *
          palette.alphaScale;
        c.fillStyle = `rgba(${palette.glint}, ${gAlpha.toFixed(3)})`;
        c.beginPath();
        c.arc(item.x, item.y, item.r * (1 - p * 0.35), 0, Math.PI * 2);
        c.fill();
      }
    }

    function renderRain(c: CanvasRenderingContext2D, dt: number) {
      const landY = getLandY();
      c.lineCap = "round";

      for (let i = 0; i < rainDrops.length; i++) {
        const d = rainDrops[i];
        d.y += d.speedY * dt;
        d.x -= d.speedY * d.slant * dt;

        const tailX = d.x + d.length * d.slant;
        const tailY = d.y - d.length;
        const topFade = Math.min(1, Math.max(0, (d.y + 8) / 56));
        const horizFade = computeHorizFade(d.x, 0.78);
        const heroShield = computeHeroShield(d.x, d.y, 0.24);
        const overComposer =
          d.x >= composerBounds.left && d.x <= composerBounds.right;
        const terminalY = overComposer ? landY : landY + 28;
        const bottomFade = overComposer
          ? 1
          : Math.min(1, Math.max(0, (terminalY - d.y) / 52));

        const alpha = Math.min(
          0.68,
          d.baseAlpha *
            (palette.isLight ? 2.05 : 1) *
            palette.alphaScale *
            topFade *
            horizFade *
            heroShield *
            bottomFade,
        );

        if (alpha > 0.012) {
          const grad = c.createLinearGradient(tailX, tailY, d.x, d.y);
          grad.addColorStop(0, `rgba(${palette.rainMid}, 0)`);
          grad.addColorStop(
            0.55,
            `rgba(${palette.rainMid}, ${(alpha * (palette.isLight ? 0.62 : 0.52)).toFixed(3)})`,
          );
          grad.addColorStop(1, `rgba(${palette.rainTip}, ${alpha.toFixed(3)})`);
          c.strokeStyle = grad;
          c.lineWidth = d.width + (palette.isLight ? 0.26 : 0);
          c.beginPath();
          c.moveTo(tailX, tailY);
          c.lineTo(d.x, d.y);
          c.stroke();
        }

        if (d.y >= terminalY) {
          if (
            overComposer &&
            activeRef.current &&
            rainRipples.length < 10 &&
            Math.random() < (d.tier === 1 ? 0.58 : 0.26)
          ) {
            rainRipples.push({
              x: d.x,
              y: landY + 0.5,
              life: 0,
              maxLife: 0.48 + Math.random() * 0.24,
              maxRx: (d.tier === 1 ? 10 : 6.5) + Math.random() * 5,
              maxRy: (d.tier === 1 ? 2.2 : 1.5) + Math.random() * 0.7,
            });
            if (
              d.tier === 1 &&
              rainSplashes.length < 8 &&
              Math.random() < 0.5
            ) {
              const dir = Math.random() < 0.5 ? -1 : 1;
              rainSplashes.push({
                x: d.x,
                y: landY,
                vx: dir * (10 + Math.random() * 14),
                vy: -(24 + Math.random() * 18),
                life: 0,
                maxLife: 0.24 + Math.random() * 0.1,
                r: 0.7 + Math.random() * 0.35,
              });
            }
          }
          rainDrops[i] = createRainDrop(false);
        }
      }

      for (let r = rainRipples.length - 1; r >= 0; r--) {
        const rip = rainRipples[r];
        rip.life += dt;
        if (rip.life >= rip.maxLife) {
          rainRipples.splice(r, 1);
          continue;
        }
        const p = rip.life / rip.maxLife;
        const ease = 1 - Math.pow(1 - p, 2);
        const rx = 1.8 + (rip.maxRx - 1.8) * ease;
        const ry = 0.8 + (rip.maxRy - 0.8) * ease;
        const rAlpha =
          (1 - p) *
          (1 - p) *
          (palette.isLight ? 0.66 : 0.42) *
          palette.alphaScale;
        c.strokeStyle = `rgba(${palette.rainTip}, ${rAlpha.toFixed(3)})`;
        c.lineWidth = palette.isLight ? 1.05 : 0.85;
        c.beginPath();
        c.ellipse(rip.x, rip.y, rx, ry, 0, 0, Math.PI * 2);
        c.stroke();
      }

      for (let s = rainSplashes.length - 1; s >= 0; s--) {
        const sp = rainSplashes[s];
        sp.life += dt;
        if (sp.life >= sp.maxLife) {
          rainSplashes.splice(s, 1);
          continue;
        }
        sp.vy += 170 * dt;
        sp.x += sp.vx * dt;
        sp.y += sp.vy * dt;
        const p = sp.life / sp.maxLife;
        const sAlpha =
          (1 - p) * (palette.isLight ? 0.68 : 0.45) * palette.alphaScale;
        c.fillStyle = `rgba(${palette.rainTip}, ${sAlpha.toFixed(3)})`;
        c.beginPath();
        c.arc(sp.x, sp.y, sp.r, 0, Math.PI * 2);
        c.fill();
      }
    }

    function renderAurora(c: CanvasRenderingContext2D, tSec: number) {
      const landY = getLandY();
      const stageSpan = Math.min(width * 0.92, 960);
      const leftEdge = width * 0.5 - stageSpan * 0.5;
      const bandTop = Math.min(landY * 0.24, 118);
      const ribbons: ReadonlyArray<{
        color: string;
        yOffset: number;
        amp: number;
        speed: number;
        phase: number;
        rx: number;
        ry: number;
        alpha: number;
      }> = [
        {
          color: palette.auroraA,
          yOffset: 0,
          amp: 26,
          speed: 0.22,
          phase: 0.4,
          rx: 135,
          ry: 92,
          alpha: palette.isLight ? 0.095 : 0.056,
        },
        {
          color: palette.auroraB,
          yOffset: 22,
          amp: 20,
          speed: -0.17,
          phase: 2.1,
          rx: 120,
          ry: 78,
          alpha: palette.isLight ? 0.082 : 0.048,
        },
        {
          color: palette.auroraC,
          yOffset: -10,
          amp: 16,
          speed: 0.14,
          phase: 4.3,
          rx: 105,
          ry: 68,
          alpha: palette.isLight ? 0.068 : 0.038,
        },
      ];

      c.save();
      c.globalCompositeOperation = palette.isLight ? "source-over" : "screen";

      for (let r = 0; r < ribbons.length; r++) {
        const rb = ribbons[r];
        const count = 9;
        for (let i = 0; i < count; i++) {
          const u = i / (count - 1);
          const x =
            leftEdge +
            u * stageSpan +
            Math.sin(tSec * rb.speed + u * 3.4 + rb.phase) * 24;
          const wave =
            Math.sin(u * Math.PI * 2.1 + tSec * rb.speed + rb.phase) * rb.amp +
            Math.cos(u * Math.PI * 1.4 - tSec * rb.speed * 0.7 + rb.phase) *
              (rb.amp * 0.45);
          const y = bandTop + rb.yOffset + wave;
          const envelope = Math.sin(u * Math.PI);
          const breath =
            0.76 + 0.24 * Math.sin(tSec * 0.45 + i * 0.8 + rb.phase);
          const peak = rb.alpha * envelope * breath;
          if (peak <= 0.004) continue;

          c.save();
          c.translate(x, y);
          c.scale(1, rb.ry / rb.rx);
          const grad = c.createRadialGradient(0, 0, 0, 0, 0, rb.rx);
          grad.addColorStop(0, `rgba(${rb.color}, ${peak.toFixed(4)})`);
          grad.addColorStop(
            0.48,
            `rgba(${rb.color}, ${(peak * 0.46).toFixed(4)})`,
          );
          grad.addColorStop(1, `rgba(${rb.color}, 0)`);
          c.fillStyle = grad;
          c.beginPath();
          c.arc(0, 0, rb.rx, 0, Math.PI * 2);
          c.fill();
          c.restore();
        }
      }

      // Subtle vertical shimmer curtains gliding slowly along the top arch
      for (let k = 0; k < 4; k++) {
        const u = 0.2 + k * 0.2 + Math.sin(tSec * 0.16 + k * 1.9) * 0.06;
        const cx = leftEdge + u * stageSpan;
        const topY = Math.max(0, bandTop - 48);
        const colH = Math.min(landY * 0.62, 230);
        const shimmer =
          (palette.isLight ? 0.078 : 0.044) *
          (0.6 + 0.4 * Math.sin(tSec * 0.55 + k * 2.3));
        const grad = c.createLinearGradient(cx, topY, cx, topY + colH);
        const colRgb = k % 2 === 0 ? palette.auroraA : palette.auroraB;
        grad.addColorStop(0, `rgba(${colRgb}, 0)`);
        grad.addColorStop(0.28, `rgba(${colRgb}, ${shimmer.toFixed(4)})`);
        grad.addColorStop(
          0.68,
          `rgba(${colRgb}, ${(shimmer * 0.38).toFixed(4)})`,
        );
        grad.addColorStop(1, `rgba(${colRgb}, 0)`);
        c.fillStyle = grad;
        c.fillRect(cx - 26, topY, 52, colH);
      }

      c.restore();
    }

    function renderMotes(
      c: CanvasRenderingContext2D,
      dt: number,
      tSec: number,
    ) {
      const landY = getLandY();
      const topLimit = 18;

      for (let i = 0; i < motes.length; i++) {
        const m = motes[i];
        m.y += m.speedY * dt;
        const drawX =
          m.x +
          Math.sin(tSec * m.swayFreq + m.phase) * m.swayAmp +
          Math.cos(tSec * m.swayFreq * 0.52 - m.phase) * (m.swayAmp * 0.4);

        const bottomFade = Math.min(1, Math.max(0, (landY + 18 - m.y) / 48));
        const topFade = Math.min(1, Math.max(0, (m.y - topLimit) / 68));
        const horizFade = computeHorizFade(drawX);
        const heroShield = computeHeroShield(drawX, m.y, 0.26);
        const pulse =
          0.42 +
          0.58 * (0.5 + 0.5 * Math.sin(tSec * m.pulseFreq + m.pulsePhase));

        const alpha = Math.min(
          0.78,
          m.baseAlpha *
            (palette.isLight ? 1.55 : 1) *
            palette.alphaScale *
            pulse *
            bottomFade *
            topFade *
            horizFade *
            heroShield,
        );

        if (alpha > 0.015) {
          const haloRgb = m.warmth > 0.42 ? palette.moteWarm : palette.moteCool;
          const coreRgb =
            palette.isLight && m.warmth <= 0.42
              ? palette.moteCool
              : palette.moteCore;
          const haloRadius =
            m.tier === 1
              ? m.radius * (palette.isLight ? 3.1 : 3.4)
              : m.radius * 2.2;
          const grad = c.createRadialGradient(
            drawX,
            m.y,
            0,
            drawX,
            m.y,
            haloRadius,
          );
          grad.addColorStop(
            0,
            `rgba(${coreRgb}, ${Math.min(1, alpha * 1.15).toFixed(3)})`,
          );
          grad.addColorStop(
            0.38,
            `rgba(${haloRgb}, ${(alpha * (palette.isLight ? 0.64 : 0.58)).toFixed(3)})`,
          );
          grad.addColorStop(1, `rgba(${haloRgb}, 0)`);
          c.fillStyle = grad;
          c.beginPath();
          c.arc(drawX, m.y, haloRadius, 0, Math.PI * 2);
          c.fill();
        }

        if (m.y <= topLimit) {
          motes[i] = createMote(false);
        }
      }
    }

    function renderStarlight(
      c: CanvasRenderingContext2D,
      dt: number,
      tSec: number,
      now: number,
    ) {
      const landY = getLandY();
      const span = Math.min(width * 0.94, 960);
      const minX = width * 0.5 - span * 0.5;
      const maxX = width * 0.5 + span * 0.5;

      for (let i = 0; i < stars.length; i++) {
        const s = stars[i];
        s.x += 1.1 * dt;
        if (s.x > maxX) s.x = minX;

        const horizFade = computeHorizFade(s.x, 0.72);
        const heroShield = computeHeroShield(s.x, s.y, 0.22);
        const bottomFade = Math.min(1, Math.max(0, (landY - 12 - s.y) / 64));
        const twinkle =
          0.38 + 0.62 * (0.5 + 0.5 * Math.sin(tSec * s.twinkleFreq + s.phase));
        const alpha = Math.min(
          0.82,
          s.baseAlpha *
            (palette.isLight ? 1.72 : 1) *
            palette.alphaScale *
            twinkle *
            horizFade *
            heroShield *
            bottomFade,
        );
        const radius = s.radius + (palette.isLight ? 0.32 : 0);

        if (alpha > 0.015) {
          const rgb = s.tint > 0.35 ? palette.starCore : palette.starTint;
          c.fillStyle = `rgba(${rgb}, ${alpha.toFixed(3)})`;
          c.beginPath();
          c.arc(s.x, s.y, radius, 0, Math.PI * 2);
          c.fill();

          if (s.cross && twinkle > 0.62) {
            const arm = (palette.isLight ? 3.2 : 2.6) + (twinkle - 0.62) * 5.2;
            const cAlpha = alpha * (palette.isLight ? 0.72 : 0.55);
            c.strokeStyle = `rgba(${palette.starCore}, ${cAlpha.toFixed(3)})`;
            c.lineWidth = palette.isLight ? 0.8 : 0.6;
            c.beginPath();
            c.moveTo(s.x - arm, s.y);
            c.lineTo(s.x + arm, s.y);
            c.moveTo(s.x, s.y - arm);
            c.lineTo(s.x, s.y + arm);
            c.stroke();
          }
        }
      }

      if (!shootingStar && activeRef.current && now >= nextShootAt) {
        const startX =
          width * 0.5 + (Math.random() - 0.28) * Math.min(width * 0.55, 480);
        const startY = 22 + Math.random() * Math.max(36, landY * 0.24);
        shootingStar = {
          x: startX,
          y: startY,
          vx: -(160 + Math.random() * 75),
          vy: 72 + Math.random() * 40,
          length: 56 + Math.random() * 34,
          life: 0,
          maxLife: 0.95 + Math.random() * 0.35,
        };
        nextShootAt = now + 5600 + Math.random() * 4400;
      }

      if (shootingStar) {
        shootingStar.life += dt;
        if (shootingStar.life >= shootingStar.maxLife) {
          shootingStar = null;
        } else {
          shootingStar.x += shootingStar.vx * dt;
          shootingStar.y += shootingStar.vy * dt;
          const p = shootingStar.life / shootingStar.maxLife;
          const env = Math.sin(p * Math.PI);
          const speed = Math.hypot(shootingStar.vx, shootingStar.vy) || 1;
          const tailX =
            shootingStar.x - (shootingStar.vx / speed) * shootingStar.length;
          const tailY =
            shootingStar.y - (shootingStar.vy / speed) * shootingStar.length;
          const sAlpha =
            env * (palette.isLight ? 0.74 : 0.52) * palette.alphaScale;
          const grad = c.createLinearGradient(
            tailX,
            tailY,
            shootingStar.x,
            shootingStar.y,
          );
          grad.addColorStop(0, `rgba(${palette.starTint}, 0)`);
          grad.addColorStop(
            0.7,
            `rgba(${palette.starTint}, ${(sAlpha * 0.52).toFixed(3)})`,
          );
          grad.addColorStop(
            1,
            `rgba(${palette.starCore}, ${sAlpha.toFixed(3)})`,
          );
          c.strokeStyle = grad;
          c.lineWidth = palette.isLight ? 1.3 : 1.05;
          c.lineCap = "round";
          c.beginPath();
          c.moveTo(tailX, tailY);
          c.lineTo(shootingStar.x, shootingStar.y);
          c.stroke();

          c.fillStyle = `rgba(${palette.starCore}, ${Math.min(1, sAlpha * 1.25).toFixed(3)})`;
          c.beginPath();
          c.arc(
            shootingStar.x,
            shootingStar.y,
            palette.isLight ? 1.4 : 1.15,
            0,
            Math.PI * 2,
          );
          c.fill();
        }
      }
    }

    function renderSakura(
      c: CanvasRenderingContext2D,
      dt: number,
      tSec: number,
    ) {
      const landY = getLandY();

      for (let i = 0; i < petals.length; i++) {
        const p = petals[i];
        p.x += p.speedX * dt;
        p.y += p.speedY * dt;
        p.angle += p.spin * dt;
        const drawX =
          p.x + Math.sin(tSec * p.swayFreq + p.tumblePhase) * p.swayAmp;

        const topFade = Math.min(1, Math.max(0, (p.y + 10) / 48));
        const horizFade = computeHorizFade(drawX, 0.8);
        const heroShield = computeHeroShield(drawX, p.y, 0.25);
        const overComposer =
          drawX >= composerBounds.left && drawX <= composerBounds.right;
        const terminalY = overComposer ? landY : landY + 26;
        const bottomFade = Math.min(
          1,
          Math.max(0, (terminalY - p.y) / (overComposer ? 24 : 52)),
        );

        const alpha = Math.min(
          0.78,
          p.baseAlpha *
            (palette.isLight ? 1.62 : 1) *
            palette.alphaScale *
            topFade *
            horizFade *
            heroShield *
            bottomFade,
        );

        if (alpha > 0.014) {
          const tumble =
            0.34 +
            0.66 * Math.abs(Math.cos(tSec * p.tumbleFreq + p.tumblePhase));
          const len = p.size * (palette.isLight ? 1.12 : 1);
          const wid = len * 0.56;
          c.save();
          c.translate(drawX, p.y);
          c.rotate(p.angle);
          c.scale(1, tumble);

          const grad = c.createLinearGradient(-len * 0.5, 0, len * 0.5, 0);
          grad.addColorStop(
            0,
            `rgba(${palette.sakuraCore}, ${(alpha * 0.72).toFixed(3)})`,
          );
          grad.addColorStop(
            0.55,
            `rgba(${p.shade > 0.45 ? palette.sakuraMid : palette.sakuraLight}, ${alpha.toFixed(3)})`,
          );
          grad.addColorStop(
            1,
            `rgba(${palette.sakuraLight}, ${(alpha * 0.88).toFixed(3)})`,
          );
          c.fillStyle = grad;
          c.beginPath();
          c.moveTo(-len * 0.52, 0);
          c.bezierCurveTo(
            -len * 0.12,
            -wid,
            len * 0.46,
            -wid * 0.72,
            len * 0.52,
            -wid * 0.14,
          );
          c.lineTo(len * 0.34, 0);
          c.lineTo(len * 0.52, wid * 0.14);
          c.bezierCurveTo(
            len * 0.46,
            wid * 0.72,
            -len * 0.12,
            wid,
            -len * 0.52,
            0,
          );
          c.closePath();
          c.fill();
          c.restore();
        }

        const outOfRight = drawX > width * 0.5 + Math.min(width * 0.5, 520);
        if (p.y >= terminalY || outOfRight) {
          if (
            overComposer &&
            p.y >= terminalY &&
            activeRef.current &&
            petalGlints.length < 6 &&
            Math.random() < 0.38
          ) {
            petalGlints.push({
              x: drawX,
              y: landY + 0.5,
              life: 0,
              maxLife: 0.7 + Math.random() * 0.4,
              r: 1.4 + Math.random() * 0.8,
            });
          }
          petals[i] = createSakuraPetal(false);
        }
      }

      for (let g = petalGlints.length - 1; g >= 0; g--) {
        const item = petalGlints[g];
        item.life += dt;
        if (item.life >= item.maxLife) {
          petalGlints.splice(g, 1);
          continue;
        }
        const progress = item.life / item.maxLife;
        const gAlpha =
          Math.sin(progress * Math.PI) *
          (palette.isLight ? 0.64 : 0.46) *
          palette.alphaScale;
        c.fillStyle = `rgba(${palette.sakuraLight}, ${gAlpha.toFixed(3)})`;
        c.beginPath();
        c.arc(item.x, item.y, item.r * (1 - progress * 0.3), 0, Math.PI * 2);
        c.fill();
      }
    }

    function renderFrame(now: number) {
      if (rafId === null || !ctx) return;
      rafId = requestAnimationFrame(renderFrame);

      if (now - lastFrameTime < FRAME_INTERVAL_MS) return;
      lastFrameTime = now;

      const dt = Math.min(0.06, Math.max(0.01, (now - lastSimTime) / 1000));
      lastSimTime = now;

      if (width <= 1 || height <= 1) return;
      const kind = activeEffectRef.current;
      ensureSimulation(kind, now);
      ctx.clearRect(0, 0, width, height);

      const tSec = now * 0.001;
      if (kind === "rime-snow") {
        renderSnow(ctx, dt, tSec);
      } else if (kind === "gentle-rain") {
        renderRain(ctx, dt);
      } else if (kind === "aurora-veil") {
        renderAurora(ctx, tSec);
      } else if (kind === "floating-motes") {
        renderMotes(ctx, dt, tSec);
      } else if (kind === "starlight-drift") {
        renderStarlight(ctx, dt, tSec, now);
      } else if (kind === "sakura-drift") {
        renderSakura(ctx, dt, tSec);
      }
    }

    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      ro = new ResizeObserver(() => {
        if (!activeRef.current && !fadingOut) return;
        syncMetrics();
        reconcileLoop();
      });
    }

    function syncResizeObserver(shouldObserve: boolean) {
      if (!ro || !stage) return;
      if (shouldObserve && !observingResize) {
        ro.observe(stage);
        const composer = stage.querySelector(".composer");
        if (composer) ro.observe(composer);
        observingResize = true;
      } else if (!shouldObserve && observingResize) {
        ro.disconnect();
        observingResize = false;
      }
    }

    function reconcileLoop() {
      const wantsStage = activeRef.current || fadingOut;
      syncResizeObserver(wantsStage);
      const shouldRun =
        wantsStage &&
        !pausedRef.current &&
        !document.hidden &&
        !prefersReducedMotion();

      if (!shouldRun) {
        stopLoop(!wantsStage || prefersReducedMotion());
        return;
      }

      if (width <= 1 || height <= 1) {
        syncMetrics();
      }
      if (width <= 1 || height <= 1) {
        if (resumeRafId === null) {
          resumeRafId = requestAnimationFrame(() => {
            resumeRafId = null;
            syncMetrics();
            reconcileLoop();
          });
        }
        return;
      }

      ensureSimulation(activeEffectRef.current, performance.now());
      if (rafId === null) {
        const now = performance.now();
        lastFrameTime = now - FRAME_INTERVAL_MS;
        lastSimTime = now;
        rafId = requestAnimationFrame(renderFrame);
      }
    }

    const syncAll = () => {
      palette = resolveEffectPalette();
      syncMetrics();
      reconcileLoop();
    };

    syncAll();

    const onVisibility = () => {
      if (!document.hidden) syncMetrics();
      reconcileLoop();
    };
    const onAppearance = () => {
      palette = resolveEffectPalette();
      reconcileLoop();
    };

    const motionQuery =
      typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-reduced-motion: reduce)")
        : null;
    const onMotionChange = () => {
      if (!prefersReducedMotion()) syncMetrics();
      reconcileLoop();
    };

    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener(APPEARANCE_EVENT, onAppearance);
    motionQuery?.addEventListener("change", onMotionChange);

    const handleStateTransition = (
      nextActive: boolean,
      nextEffect: WelcomeEffect,
      nextPaused: boolean,
      nextInstant: boolean,
    ) => {
      if (exitTimer !== null) {
        clearTimeout(exitTimer);
        exitTimer = null;
      }
      if (nextEffect !== "none" && nextEffect !== initializedEffect) {
        resetAllSimulations();
      }
      if (nextActive) {
        fadingOut = false;
        syncMetrics();
        reconcileLoop();
        return;
      }
      if (
        rafId !== null &&
        !nextInstant &&
        !nextPaused &&
        !document.hidden &&
        !prefersReducedMotion()
      ) {
        fadingOut = true;
        exitTimer = setTimeout(() => {
          fadingOut = false;
          resetAllSimulations();
          syncResizeObserver(false);
          stopLoop(true);
        }, EXIT_FADE_MS);
      } else {
        fadingOut = false;
        resetAllSimulations();
        syncResizeObserver(false);
        stopLoop(true);
      }
    };

    (
      canvas as HTMLCanvasElement & {
        __syncSnowState?: (
          a: boolean,
          e: WelcomeEffect,
          p: boolean,
          i: boolean,
        ) => void;
      }
    ).__syncSnowState = handleStateTransition;

    return () => {
      if (exitTimer !== null) clearTimeout(exitTimer);
      stopLoop(true);
      syncResizeObserver(false);
      ro?.disconnect();
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener(APPEARANCE_EVENT, onAppearance);
      motionQuery?.removeEventListener("change", onMotionChange);
      delete (
        canvas as HTMLCanvasElement & {
          __syncSnowState?: (
            a: boolean,
            e: WelcomeEffect,
            p: boolean,
            i: boolean,
          ) => void;
        }
      ).__syncSnowState;
    };
  }, [stageRef]);

  useEffect(() => {
    const canvas = canvasRef.current as
      | (HTMLCanvasElement & {
          __syncSnowState?: (
            a: boolean,
            e: WelcomeEffect,
            p: boolean,
            i: boolean,
          ) => void;
        })
      | null;
    canvas?.__syncSnowState?.(effectActive, effect, paused, instantExit);
  }, [effectActive, effect, paused, instantExit]);

  const renderedEffect = effect !== "none" ? effect : activeEffectRef.current;

  return (
    <>
      <div
        className="welcome-ambient-spotlight"
        data-active={spotlightActive}
        data-effect={effect}
        data-instant={instantExit}
        aria-hidden="true"
      />
      <div
        className="welcome-snow-stage"
        data-active={effectActive}
        data-effect={renderedEffect}
        data-instant={instantExit}
        aria-hidden="true"
      >
        <div className="welcome-snow-dither" />
        <canvas
          ref={canvasRef}
          width={0}
          height={0}
          className="welcome-snow-canvas"
        />
      </div>
      {effectActive && (
        <FloatingPill
          className="welcome-snow-hide"
          aria-label="隐藏动效"
          title="关闭界面动效（可在「设置 → 外观 → 界面动效」中重新开启）"
          onClick={onHide}
        >
          <span>隐藏动效</span>
          <X size={12.5} strokeWidth={1.8} aria-hidden="true" />
        </FloatingPill>
      )}
    </>
  );
}

/**
 * Effect-matched top-edge accents on `.composer` during blank New Task states:
 * powdery snow crest + inner-corner rime filaments for `rime-snow`, or a subtle
 * top-edge ambient sheen tailored to each of the other built-in effects.
 */
export function ComposerWinterDecor({
  effect = "rime-snow",
  active,
  runningStream = false,
  instantExit = false,
}: {
  effect?: WelcomeEffect;
  active: boolean;
  runningStream?: boolean;
  instantExit?: boolean;
}) {
  const uid = useId().replace(/:/g, "");
  const crestGradId = `composer-snow-crest-${uid}`;
  const frostLeftId = `composer-frost-left-${uid}`;
  const frostRightId = `composer-frost-right-${uid}`;
  const lastActiveEffect = useRef<ActiveWelcomeEffect>("rime-snow");
  if (effect !== "none") {
    lastActiveEffect.current = effect;
  }
  const visualEffect = effect !== "none" ? effect : lastActiveEffect.current;
  const isSnow = visualEffect === "rime-snow";

  return (
    <>
      <svg
        className="composer-snow-crest"
        data-active={active && isSnow}
        data-instant={instantExit}
        viewBox="0 0 720 8"
        preserveAspectRatio="none"
        aria-hidden="true"
      >
        <defs>
          <linearGradient id={crestGradId} x1="0" y1="0" x2="1" y2="0">
            <stop
              offset="0%"
              stopColor="var(--welcome-crest-mid)"
              stopOpacity="0"
            />
            <stop
              offset="7%"
              stopColor="var(--welcome-crest-peak)"
              stopOpacity="0.72"
            />
            <stop
              offset="28%"
              stopColor="var(--welcome-crest-peak)"
              stopOpacity="0.95"
            />
            <stop
              offset="52%"
              stopColor="var(--welcome-crest-peak)"
              stopOpacity="0.82"
            />
            <stop
              offset="76%"
              stopColor="var(--welcome-crest-peak)"
              stopOpacity="0.94"
            />
            <stop
              offset="93%"
              stopColor="var(--welcome-crest-peak)"
              stopOpacity="0.7"
            />
            <stop
              offset="100%"
              stopColor="var(--welcome-crest-mid)"
              stopOpacity="0"
            />
          </linearGradient>
        </defs>
        <path
          d="M0,6.5 Q24,4.2 58,5.1 T126,3.6 T204,4.8 T282,3.2 T364,4.6 T442,3.4 T528,4.9 T612,3.5 T684,4.7 L720,6.5 L720,8 L0,8 Z"
          fill="var(--welcome-crest-glow)"
        />
        <path
          d="M4,6.4 C28,5.2 44,3.8 68,4.7 C94,5.6 116,3.1 148,3.9 C182,4.8 206,5.4 238,4.1 C268,2.9 294,4.6 328,4.8 C362,5.0 392,3.0 426,3.8 C458,4.6 488,5.3 522,4.0 C556,2.8 586,4.5 620,4.2 C654,3.9 682,4.9 716,6.4 L716,6.9 L4,6.9 Z"
          fill={`url(#${crestGradId})`}
        />
      </svg>

      <div
        className="composer-frost-clip"
        data-active={active && isSnow}
        data-instant={instantExit}
        aria-hidden="true"
      >
        <svg
          width="136"
          height="72"
          viewBox="0 0 136 72"
          className="composer-frost-corner composer-frost-corner--left"
        >
          <defs>
            <radialGradient id={frostLeftId} cx="0%" cy="0%" r="85%">
              <stop
                offset="0%"
                stopColor="var(--welcome-crest-peak)"
                stopOpacity="0.14"
              />
              <stop
                offset="48%"
                stopColor="var(--color-primary)"
                stopOpacity="0.05"
              />
              <stop
                offset="100%"
                stopColor="var(--color-primary)"
                stopOpacity="0"
              />
            </radialGradient>
          </defs>
          <rect width="136" height="72" fill={`url(#${frostLeftId})`} />
          <g
            stroke="var(--welcome-crest-peak)"
            strokeLinecap="round"
            fill="none"
            opacity="0.22"
          >
            <path
              d="M2,14 L18,6 M11,9 L15,3 M2,26 L26,11 M16,17 L24,16"
              strokeWidth="0.65"
            />
            <path d="M8,2 L22,12 M15,7 L21,4 M28,2 L42,9" strokeWidth="0.55" />
          </g>
          <circle
            cx="12"
            cy="11"
            r="0.8"
            fill="var(--welcome-crest-peak)"
            opacity="0.35"
          />
          <circle
            cx="25"
            cy="7"
            r="0.65"
            fill="var(--welcome-crest-peak)"
            opacity="0.28"
          />
          <circle
            cx="7"
            cy="22"
            r="0.7"
            fill="var(--welcome-crest-peak)"
            opacity="0.25"
          />
        </svg>

        <svg
          width="154"
          height="96"
          viewBox="0 0 154 96"
          className="composer-frost-corner composer-frost-corner--right"
        >
          <defs>
            <radialGradient id={frostRightId} cx="100%" cy="0%" r="88%">
              <stop
                offset="0%"
                stopColor="var(--welcome-crest-peak)"
                stopOpacity="0.17"
              />
              <stop
                offset="45%"
                stopColor="var(--color-primary)"
                stopOpacity="0.06"
              />
              <stop
                offset="100%"
                stopColor="var(--color-primary)"
                stopOpacity="0"
              />
            </radialGradient>
          </defs>
          <rect width="154" height="96" fill={`url(#${frostRightId})`} />
          <g
            stroke="var(--welcome-crest-peak)"
            strokeLinecap="round"
            fill="none"
            opacity="0.26"
          >
            <path
              d="M152,12 L128,24 M138,19 L131,14 M144,16 L140,25"
              strokeWidth="0.7"
            />
            <path
              d="M146,2 L122,15 M132,9 L124,6 M118,2 L104,10"
              strokeWidth="0.6"
            />
            <path d="M152,28 L134,38 M143,33 L136,32" strokeWidth="0.55" />
          </g>
          <circle
            cx="141"
            cy="11"
            r="0.9"
            fill="var(--welcome-crest-peak)"
            opacity="0.42"
          />
          <circle
            cx="127"
            cy="8"
            r="0.7"
            fill="var(--welcome-crest-peak)"
            opacity="0.3"
          />
          <circle
            cx="146"
            cy="24"
            r="0.75"
            fill="var(--welcome-crest-peak)"
            opacity="0.32"
          />
          <circle
            cx="116"
            cy="14"
            r="0.6"
            fill="var(--welcome-crest-peak)"
            opacity="0.22"
          />
        </svg>
      </div>

      <div
        className="composer-effect-sheen"
        data-active={active && !isSnow}
        data-effect={visualEffect}
        data-instant={instantExit}
        aria-hidden="true"
      />

      <div
        className="composer-running-stream"
        data-active={runningStream}
        data-effect={visualEffect}
        aria-hidden="true"
      />
    </>
  );
}
