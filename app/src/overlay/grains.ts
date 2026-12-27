// Grains Obsidienne floating bar renderer (Canvas 2D HiDPI + damped springs).
// Pure visual engine: reads only normalized audio levels and fixed short French
// state labels, never dictated text. Stops its rAF loop completely when hidden.

import { speechLevel } from "../lib/waveform";
import type { OutcomeMeaning } from "./model";

export type GrainsState = "hidden" | "preparing" | "listening" | "finalizing" | "outcome";

export interface GrainsUpdate {
  state: GrainsState;
  meaning?: OutcomeMeaning;
  label?: string;
  warn?: boolean;
}

export interface GrainsRenderer {
  readonly active: boolean;
  setState(next: GrainsUpdate): void;
  pushLevel(rawLevel: number): void;
  destroy(): void;
}

const TAU = Math.PI * 2;
const { sin, abs, exp, min, max, round, floor, hypot } = Math;
const clamp = (v: number, lo = 0, hi = 1): number => (v < lo ? lo : v > hi ? hi : v);
const lerp = (a: number, b: number, t: number): number => a + (b - a) * t;
const smoothstep = (a: number, b: number, x: number): number => {
  const u = clamp((x - a) / (b - a));
  return u * u * (3 - 2 * u);
};

class Spring {
  x: number;
  t: number;
  v = 0;
  private readonly k: number;
  private readonly d: number;

  constructor(initial = 0, freq = 3.2, damp = 0.92) {
    this.x = initial;
    this.t = initial;
    this.k = (freq * TAU) ** 2;
    this.d = 2 * damp * freq * TAU;
  }

  step(dt: number): number {
    const h = dt / 4;
    for (let i = 0; i < 4; i += 1) {
      this.v += ((this.t - this.x) * this.k - this.v * this.d) * h;
      this.x += this.v * h;
    }
    return this.x;
  }

  snap(value: number): void {
    this.x = value;
    this.t = value;
    this.v = 0;
  }

  settled(eps = 0.004): boolean {
    return abs(this.t - this.x) < eps && abs(this.v) < eps * 8;
  }
}

function resamplePolyline(points: readonly [number, number][], count: number): [number, number][] {
  const dists = [0];
  for (let i = 1; i < points.length; i += 1) {
    dists.push(dists[i - 1] + hypot(points[i][0] - points[i - 1][0], points[i][1] - points[i - 1][1]));
  }
  const total = dists[dists.length - 1] || 1;
  return Array.from({ length: count }, (_, idx) => {
    const target = (total * idx) / (count - 1);
    let j = 0;
    while (j < dists.length - 2 && dists[j + 1] < target) j += 1;
    const span = dists[j + 1] - dists[j] || 1;
    const u = (target - dists[j]) / span;
    return [lerp(points[j][0], points[j + 1][0], u), lerp(points[j][1], points[j + 1][1], u)];
  });
}

// Logical geometry matching overlay.rs (420 x 76).
const LOGICAL_W = 420;
const LOGICAL_H = 76;
const CX = LOGICAL_W / 2;
const CY = 38;
const PILL_H = 28;
const MAX_PILL_W = LOGICAL_W - 28;

// 9 persistent grains: same beads from preparing through outcome.
const DOT_COUNT = 9;
const MID = (DOT_COUNT - 1) / 2;
const DOT_SIZE = 3.1;
const LISTEN_SPACING = 8.2;
const PREP_SPACING = 6.8;
const WORK_SPACING = 6.9;
const MAX_STRETCH = 14.8;
const ICON_INSET_X = 16;
const LABEL_INSET_X = 31;

const CHECK_POINTS = resamplePolyline(
  [
    [-4.8, 0.5],
    [-1.3, 4.0],
    [5.2, -3.6],
  ],
  DOT_COUNT,
);

const GRID_POINTS: readonly [number, number][] = Array.from({ length: DOT_COUNT }, (_, i) => [
  (i % 3) - 1,
  floor(i / 3) - 1,
]);

const CROSS_POINTS: readonly [number, number][] = [
  [-2, -2],
  [-1, -1],
  [0, 0],
  [1, 1],
  [2, 2],
  [2, -2],
  [1, -1],
  [-1, 1],
  [-2, 2],
];

const ENVELOPE = Array.from({ length: DOT_COUNT }, (_, i) => {
  const d = abs(i - MID) / MID;
  return 0.44 + 0.56 * (1 - d * d * 0.82);
});

const LABEL_FONT = '550 12px "Hanken Grotesk Sambler", "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif';

interface DotSpring {
  x: Spring;
  y: Spring;
  h: Spring;
  s: Spring;
  op: Spring;
}

export function createGrainsRenderer(
  canvas: HTMLCanvasElement,
  reducedMotion: boolean,
  onCleared?: () => void,
): GrainsRenderer {
  const ctx = typeof canvas.getContext === "function" ? canvas.getContext("2d") : null;
  if (!ctx || reducedMotion) {
    return {
      active: false,
      setState() {},
      pushLevel() {},
      destroy() {},
    };
  }

  let dpr = clamp(window.devicePixelRatio || 1, 1, 3);
  const configureBackingStore = () => {
    dpr = clamp(window.devicePixelRatio || 1, 1, 3);
    canvas.width = round(LOGICAL_W * dpr);
    canvas.height = round(LOGICAL_H * dpr);
    canvas.style.width = `${LOGICAL_W}px`;
    canvas.style.height = `${LOGICAL_H}px`;
  };
  configureBackingStore();

  const measureLabel = (text: string): number => {
    ctx.font = LABEL_FONT;
    return ctx.measureText(text).width;
  };

  // Pill and decoration springs.
  const vis = new Spring(0, 3.6, 0.94);
  const pillW = new Spring(88, 3.2, 0.88);
  const pillH = new Spring(PILL_H, 3.2, 0.92);
  const textOp = new Spring(0, 3.0, 1);
  const shimmer = new Spring(0, 2.8, 1);
  const toneOk = new Spring(0, 3.2, 1);
  const toneWarn = new Spring(0, 3.2, 1);
  const toneErr = new Spring(0, 3.2, 1);
  const toneNeutral = new Spring(0, 3.2, 1);

  const dots: DotSpring[] = Array.from({ length: DOT_COUNT }, (_, i) => ({
    x: new Spring((i - MID) * PREP_SPACING, 5.0, 0.91),
    y: new Spring(0, 5.0, 0.91),
    h: new Spring(DOT_SIZE, 6.6, 0.88),
    s: new Spring(DOT_SIZE, 4.0, 0.96),
    op: new Spring(0.4, 4.4, 1),
  }));

  // Smooth voice level history for center-outward wave propagation.
  let rawTarget = 0;
  let smoothLevel = 0;
  let elapsedVoice = 0;
  const history: [number, number][] = [[0, 0]];

  const sampleVoice = (delaySec: number): number => {
    const t = elapsedVoice - delaySec;
    for (let i = history.length - 1; i > 0; i -= 1) {
      if (history[i - 1][0] <= t) {
        const a = history[i - 1];
        const b = history[i];
        return lerp(a[1], b[1], clamp((t - a[0]) / (b[0] - a[0] || 1)));
      }
    }
    return history[0]?.[1] ?? 0;
  };

  let state: GrainsState = "hidden";
  let prevState: GrainsState = "hidden";
  let meaning: OutcomeMeaning | undefined;
  let prevMeaning: OutcomeMeaning | undefined;
  let label = "";
  let showLabel = false;
  let warn = false;
  let stateTime = 0;
  let destroyed = false;
  let rafId = 0;
  let lastTs: number | null = null;

  const targetWidthFor = (next: GrainsUpdate): number => {
    switch (next.state) {
      case "hidden":
        return pillW.t;
      case "preparing":
        return 88;
      case "listening":
        return 96;
      case "finalizing":
        return 78;
      case "outcome": {
        if (next.meaning === "inserted") return 34;
        const text = next.label ?? "";
        return min(MAX_PILL_W, max(78, round(measureLabel(text) + LABEL_INSET_X + 16)));
      }
    }
  };

  const resetVoice = () => {
    rawTarget = 0;
    smoothLevel = 0;
    history.length = 0;
    history.push([elapsedVoice, 0]);
  };

  const snapDotsToPrepLine = () => {
    dots.forEach((d, i) => {
      d.x.snap((i - MID) * PREP_SPACING);
      d.y.snap(0);
      d.h.snap(DOT_SIZE * 0.9);
      d.s.snap(DOT_SIZE * 0.9);
      d.op.snap(0.45);
    });
  };

  const schedule = () => {
    if (destroyed || rafId !== 0) return;
    rafId = window.requestAnimationFrame(tick);
  };

  const drawFrame = (dt: number) => {
    stateTime += dt;
    elapsedVoice += dt;

    // Step voice envelope & ring history.
    const voiceInput = state === "listening" ? rawTarget : 0;
    const rate = voiceInput > smoothLevel ? 24 : 9;
    smoothLevel += (voiceInput - smoothLevel) * (1 - exp(-dt * rate));
    if (smoothLevel < 0.001 && voiceInput === 0) smoothLevel = 0;
    history.push([elapsedVoice, smoothLevel]);
    while (history.length > 2 && history[0][0] < elapsedVoice - 0.6) {
      history.shift();
    }

    // Step capsule springs.
    textOp.t = showLabel && stateTime > 0.14 ? 1 : 0;
    vis.step(dt);
    pillW.step(dt);
    pillH.step(dt);
    textOp.step(dt);
    shimmer.step(dt);
    toneOk.step(dt);
    toneWarn.step(dt);
    toneErr.step(dt);
    toneNeutral.step(dt);

    const activeKind = state === "hidden" ? prevState : state;
    const activeMeaning = state === "hidden" ? prevMeaning : meaning;
    const iconX = -pillW.x / 2 + ICON_INSET_X;

    // Step all 9 persistent dot springs.
    for (let i = 0; i < DOT_COUNT; i += 1) {
      const d = dots[i];
      const dist = abs(i - MID);
      let x = d.x.t;
      let y = 0;
      let h = DOT_SIZE;
      let s = DOT_SIZE;
      let op = 0.94;

      if (activeKind === "preparing") {
        // Micro-Matrix 11 calm dimmed horizontal line rippling softly.
        x = (i - MID) * PREP_SPACING;
        y = 0;
        s = DOT_SIZE * 0.88;
        h = s;
        op = 0.3 + 0.28 * sin(stateTime * 5.0 + i * 0.48);
      } else if (activeKind === "listening") {
        const v = sampleVoice(dist * 0.032);
        const organic = 0.87 + 0.13 * sin(elapsedVoice * 8.2 + i * 1.15);
        x = (i - MID) * LISTEN_SPACING;
        y = 0;
        s = DOT_SIZE;
        h = DOT_SIZE + ENVELOPE[i] * MAX_STRETCH * clamp(v * organic * 1.08);
        op = 0.72 + 0.28 * clamp(v * 1.45);
      } else if (activeKind === "finalizing") {
        const u = (((stateTime * 1.05 - i * 0.072) % 1) + 1) % 1;
        const bump = exp(-(((u - 0.28) / 0.13) ** 2));
        x = (i - MID) * WORK_SPACING;
        y = -3.4 * bump;
        s = DOT_SIZE * (0.9 + 0.28 * bump);
        h = s;
        op = 0.48 + 0.52 * bump;
      } else if (activeKind === "outcome") {
        if (activeMeaning === "inserted") {
          x = CHECK_POINTS[i][0];
          y = CHECK_POINTS[i][1];
          s = DOT_SIZE * 0.72;
          h = s;
          op = 1;
        } else if (activeMeaning === "copied") {
          x = iconX + CHECK_POINTS[i][0];
          y = CHECK_POINTS[i][1];
          s = DOT_SIZE * 0.72;
          h = s;
          op = 1;
        } else if (activeMeaning === "kept") {
          x = iconX + GRID_POINTS[i][0] * 3.8;
          y = GRID_POINTS[i][1] * 3.8;
          s = DOT_SIZE * 0.76;
          h = s;
          op = 1;
        } else if (activeMeaning === "error" || activeMeaning === "refused") {
          x = iconX + CROSS_POINTS[i][0] * 2.05;
          y = CROSS_POINTS[i][1] * 2.05;
          s = DOT_SIZE * 0.7;
          h = s;
          op = 1;
        } else {
          // Neutral outcome (Annulé / Aucun texte): clean centered short dash.
          x = iconX + (i - MID) * 1.2;
          y = 0;
          s = DOT_SIZE * 0.72;
          h = s;
          op = 0.9;
        }
      }

      d.x.t = x;
      d.y.t = y;
      d.h.t = h;
      d.s.t = s;
      d.op.t = op;
      d.x.step(dt);
      d.y.step(dt);
      d.h.step(dt);
      d.s.step(dt);
      d.op.step(dt);
    }

    // Paint frame on HiDPI canvas.
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, LOGICAL_W, LOGICAL_H);

    const v = vis.x;
    if (v < 0.008) return;

    const alpha = clamp(v * 1.15);
    const scale = 0.8 + 0.2 * v;
    const w = max(pillW.x, pillH.x);
    const h = pillH.x;
    const r = h / 2;

    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.translate(CX, CY + (1 - v) * 8);
    ctx.scale(scale, scale);

    // Matte obsidian capsule with soft elevation shadow.
    ctx.beginPath();
    ctx.roundRect(-w / 2, -h / 2, w, h, r);
    ctx.shadowColor = "rgba(0, 0, 0, 0.54)";
    ctx.shadowBlur = 13 * dpr;
    ctx.shadowOffsetY = 4 * dpr;
    const fillGrad = ctx.createLinearGradient(0, -h / 2, 0, h / 2);
    fillGrad.addColorStop(0, "#1d1f24");
    fillGrad.addColorStop(1, "#111216");
    ctx.fillStyle = fillGrad;
    ctx.fill();
    ctx.shadowColor = "transparent";
    ctx.shadowBlur = 0;
    ctx.shadowOffsetY = 0;

    // Subtle specular top-edge highlight inside the pill.
    ctx.save();
    ctx.beginPath();
    ctx.roundRect(-w / 2 + 0.5, -h / 2 + 0.5, w - 1, h - 1, r - 0.5);
    ctx.clip();
    ctx.beginPath();
    ctx.moveTo(-w / 2 + r * 0.7, -h / 2 + 0.8);
    ctx.lineTo(w / 2 - r * 0.7, -h / 2 + 0.8);
    ctx.strokeStyle = "rgba(255, 255, 255, 0.22)";
    ctx.lineWidth = 1;
    ctx.stroke();

    // Subtle specular shimmer sweep during processing.
    if (shimmer.x > 0.02) {
      const sx = lerp(-w * 0.85, w * 0.85, (stateTime * 0.78) % 1);
      const sGrad = ctx.createLinearGradient(sx - 24, 0, sx + 24, 0);
      sGrad.addColorStop(0, "transparent");
      sGrad.addColorStop(0.5, "rgba(255, 255, 255, 0.13)");
      sGrad.addColorStop(1, "transparent");
      ctx.globalAlpha = alpha * shimmer.x;
      ctx.fillStyle = sGrad;
      ctx.fillRect(-w / 2, -h / 2, w, h);
      ctx.globalAlpha = alpha;
    }
    ctx.restore();

    // Crisp outer double-contrast hairline ring (legible on both dark & white windows).
    ctx.beginPath();
    ctx.roundRect(-w / 2 - 0.5, -h / 2 - 0.5, w + 1, h + 1, r + 0.5);
    ctx.strokeStyle = "rgba(255, 255, 255, 0.16)";
    ctx.lineWidth = 1;
    ctx.stroke();

    // Blend dot color smoothly between pure white and semantic outcome colors.
    const rCh = lerp(
      lerp(lerp(lerp(248, 58, toneOk.x), 248, toneWarn.x), 255, toneErr.x),
      158,
      toneNeutral.x,
    );
    const gCh = lerp(
      lerp(lerp(lerp(250, 218, toneOk.x), 188, toneWarn.x), 112, toneErr.x),
      168,
      toneNeutral.x,
    );
    const bCh = lerp(
      lerp(lerp(lerp(252, 162, toneOk.x), 72, toneWarn.x), 104, toneErr.x),
      182,
      toneNeutral.x,
    );
    const dotColor = `rgb(${round(rCh)},${round(gCh)},${round(bCh)})`;

    ctx.fillStyle = dotColor;
    for (let i = 0; i < DOT_COUNT; i += 1) {
      const d = dots[i];
      if (d.op.x < 0.02) continue;
      const dw = max(1.2, d.s.x);
      const dh = max(dw, d.h.x);
      ctx.globalAlpha = alpha * clamp(d.op.x);
      ctx.beginPath();
      ctx.roundRect(d.x.x - dw / 2, d.y.x - dh / 2, dw, dh, dw / 2);
      ctx.fill();
    }

    // Smooth connecting check stroke once the 9 dots align on "inserted" or "copied".
    if (activeKind === "outcome" && (activeMeaning === "inserted" || activeMeaning === "copied")) {
      const strokeAlpha = smoothstep(0.14, 0.34, state === "hidden" ? 1 : stateTime);
      if (strokeAlpha > 0.01) {
        ctx.globalAlpha = alpha * strokeAlpha;
        ctx.strokeStyle = dotColor;
        ctx.lineWidth = DOT_SIZE * 0.78;
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.beginPath();
        for (let i = 0; i < DOT_COUNT; i += 1) {
          if (i === 0) ctx.moveTo(dots[i].x.x, dots[i].y.x);
          else ctx.lineTo(dots[i].x.x, dots[i].y.x);
        }
        ctx.stroke();
      }
    }

    // Outcome label (never shown for "inserted" — checkmark alone stays discreet).
    if (textOp.x > 0.02 && label) {
      ctx.save();
      ctx.beginPath();
      ctx.roundRect(-w / 2, -h / 2, w - 8, h, r);
      ctx.clip();
      ctx.globalAlpha = alpha * clamp(textOp.x);
      ctx.fillStyle = "#f4f6fa";
      ctx.font = LABEL_FONT;
      ctx.textBaseline = "middle";
      ctx.fillText(label, -w / 2 + LABEL_INSET_X - (1 - textOp.x) * 5, 0.5);
      ctx.restore();
    }

    ctx.restore();
  };

  const tick = (now: number) => {
    rafId = 0;
    if (destroyed) return;
    const rawDt = lastTs === null ? 1 / 60 : (now - lastTs) / 1000;
    lastTs = now;
    const dt = clamp(rawDt, 0.002, 0.04);

    if (window.devicePixelRatio && abs(clamp(window.devicePixelRatio, 1, 3) - dpr) > 0.01) {
      configureBackingStore();
    }

    drawFrame(dt);

    // Keep animating while active or while springs are still settling into hidden.
    const stillVisible = state !== "hidden" || !vis.settled(0.005);
    if (stillVisible) {
      rafId = window.requestAnimationFrame(tick);
    } else {
      lastTs = null;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, LOGICAL_W, LOGICAL_H);
      onCleared?.();
    }
  };

  return {
    active: true,
    setState(next) {
      if (destroyed) return;
      const enteringFromHidden = state === "hidden" && next.state !== "hidden";
      const stateChanged =
        next.state !== state || next.meaning !== meaning || next.label !== label || Boolean(next.warn) !== warn;
      if (!stateChanged) return;

      const wasHidden = state === "hidden";
      if (!wasHidden) {
        prevState = state;
        prevMeaning = meaning;
      }
      state = next.state;
      meaning = next.meaning;
      warn = Boolean(next.warn);
      if (next.state === "outcome" && next.label) {
        label = next.label;
      }
      if (next.state !== "hidden") {
        showLabel = next.state === "outcome" && next.meaning !== "inserted" && Boolean(next.label);
        if (!showLabel) {
          label = "";
        }
        // Keep stateTime intact while fading into hidden so outcome labels do not flicker out for 140 ms.
        stateTime = 0;
      }

      if (state !== "listening") {
        resetVoice();
      }

      const targetW = targetWidthFor(next);
      vis.t = state === "hidden" ? 0 : 1;
      if (state !== "hidden") {
        if (enteringFromHidden && vis.x < 0.05) {
          // Start cleanly at the target width (especially the Micro-Matrix 11
          // preparing line) so the pill rises smoothly without width jitter.
          pillW.snap(targetW);
          pillH.snap(PILL_H);
          if (state === "preparing" || state === "listening") {
            snapDotsToPrepLine();
          }
        }
        pillW.t = targetW;
        pillH.t = PILL_H;

        // Preserve semantic dot tint while fading out instead of snapping back to white.
        toneOk.t = state === "outcome" && (meaning === "inserted" || meaning === "copied") ? 1 : 0;
        toneWarn.t =
          (state === "outcome" && meaning === "kept") || (state === "listening" && warn) ? 1 : 0;
        toneErr.t = state === "outcome" && (meaning === "error" || meaning === "refused") ? 1 : 0;
        toneNeutral.t = state === "outcome" && meaning === "neutral" ? 1 : 0;
      }

      shimmer.t = state === "finalizing" ? 1 : 0;

      if (state !== "hidden" || vis.x > 0.005) {
        schedule();
      } else if (!wasHidden && rafId === 0) {
        ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
        ctx.clearRect(0, 0, LOGICAL_W, LOGICAL_H);
        onCleared?.();
      }
    },

    pushLevel(rawLevel) {
      if (destroyed || state !== "listening") return;
      rawTarget = speechLevel(rawLevel);
      schedule();
    },

    destroy() {
      destroyed = true;
      if (rafId !== 0) {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
    },
  };
}
