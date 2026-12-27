// Level-driven voice bars, shared by the main window and the floating bar.
// Plain DOM, no framework: a few `transform: scaleY()` writes per frame.
// The newest level enters at the center and glides continuously outwards with
// dt-independent smoothing, so 60/120/144/240 Hz displays render the exact same
// motion. Purely visual (callers hide it from assistive technologies); with
// reduced motion the bars rest.

export interface Waveform {
  /** A raw level in 0..1 (−60..0 dBFS, linear) from `sambler://level`. */
  push(level: number): void;
  /** Back to rest (silence). */
  reset(): void;
  destroy(): void;
}

const FLOOR = 0.16;
const SPAN = 0.6;
const KNEE_EXPONENT = 1.35;

/** Map the dBFS-linear level to a visual amount: room noise rests, speech fills smoothly. */
export function speechLevel(raw: number): number {
  const level = Number.isFinite(raw) ? raw : 0;
  const normalized = Math.min(1, Math.max(0, (level - FLOOR) / SPAN));
  return normalized === 0 || normalized === 1 ? normalized : normalized ** KNEE_EXPONENT;
}

const REST = 0.16;
const STEP_MS = 45;
const ATTACK_TAU_MS = 28;
const RELEASE_TAU_MS = 105;
const MIN_DT_MS = 1;
const MAX_DT_MS = 64;

export function prefersReducedMotion(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export function createWaveform(root: HTMLElement, count: number, reducedMotion = prefersReducedMotion()): Waveform {
  let bars = Array.from(root.children) as HTMLElement[];
  if (bars.length !== count) {
    root.replaceChildren();
    bars = Array.from({ length: count }, () => {
      const bar = document.createElement("span");
      bar.className = "wave__bar";
      root.appendChild(bar);
      return bar;
    });
  }
  const center = (count - 1) / 2;
  const reach = Math.ceil(center) + 2;
  const history = new Float32Array(reach);
  let target = 0;
  let shown = 0;
  let phase = 0;
  let elapsedSec = 0;
  let lastTime: number | null = null;
  let scheduledAt: number | null = null;
  let frame = 0;
  const raf = typeof window.requestAnimationFrame === "function" && !reducedMotion;

  const sampleAt = (distance: number): number => {
    if (distance <= 0) return shown;
    if (phase > 0 && distance <= phase) {
      const frac = distance / phase;
      return shown + (history[0] - shown) * frac;
    }
    const idx = distance - phase;
    const i0 = Math.floor(idx);
    const frac = idx - i0;
    const a = i0 < reach ? history[i0] : 0;
    const b = i0 + 1 < reach ? history[i0 + 1] : 0;
    return a + (b - a) * frac;
  };

  const paint = () => {
    for (let i = 0; i < count; i += 1) {
      const distance = Math.abs(i - center);
      const envelope = 1 - (distance / (center + 1)) ** 2 * 0.6;
      const organic = 0.94 + 0.1 * Math.sin(elapsedSec * 5.2 + i * 1.7) * Math.cos(elapsedSec * 3.1 - i * 0.9);
      const amount = Math.min(1, Math.max(0, sampleAt(distance) * envelope * organic));
      bars[i].style.transform = `scaleY(${(REST + (1 - REST) * amount).toFixed(3)})`;
    }
  };

  const rest = () => {
    for (const bar of bars) bar.style.transform = `scaleY(${REST})`;
  };

  const tick = (time: number) => {
    frame = 0;
    let rawDt: number;
    if (lastTime !== null) {
      rawDt = time - lastTime;
    } else if (scheduledAt !== null) {
      const delta = time - scheduledAt;
      rawDt = delta >= -16 && delta <= 100 ? delta : 16.667;
    } else {
      rawDt = 16.667;
    }
    const dt = Math.min(MAX_DT_MS, Math.max(MIN_DT_MS, rawDt));
    lastTime = time;
    scheduledAt = null;

    const alpha = 1 - Math.exp(-dt / (target > shown ? ATTACK_TAU_MS : RELEASE_TAU_MS));
    shown += (target - shown) * alpha;
    if (Math.abs(target - shown) < 0.001) shown = target;

    elapsedSec += dt / 1000;
    phase += dt / STEP_MS;
    while (phase >= 1) {
      history.copyWithin(1, 0, reach - 1);
      history[0] = shown;
      phase -= 1;
    }

    paint();
    const moving = target > 0.004 || shown > 0.004 || history.some((value) => value > 0.004);
    if (moving) {
      frame = window.requestAnimationFrame(tick);
    } else {
      lastTime = null;
      shown = 0;
      phase = 0;
      history.fill(0);
      rest();
    }
  };

  const schedule = () => {
    if (raf && !frame) {
      if (lastTime === null && scheduledAt === null && typeof performance !== "undefined") {
        scheduledAt = performance.now();
      }
      frame = window.requestAnimationFrame(tick);
    }
  };

  rest();

  return {
    push(level) {
      root.dataset.level = (Number.isFinite(level) ? Math.min(1, Math.max(0, level)) : 0).toFixed(2);
      target = speechLevel(level);
      if (reducedMotion) return;
      if (raf) schedule();
      else {
        history.copyWithin(1, 0, reach - 1);
        shown = target;
        history[0] = target;
        phase = 0;
        paint();
      }
    },
    reset() {
      root.dataset.level = "0.00";
      target = 0;
      shown = 0;
      phase = 0;
      elapsedSec = 0;
      lastTime = null;
      scheduledAt = null;
      history.fill(0);
      if (frame) window.cancelAnimationFrame(frame);
      frame = 0;
      rest();
    },
    destroy() {
      if (frame) window.cancelAnimationFrame(frame);
      frame = 0;
      lastTime = null;
      scheduledAt = null;
    },
  };
}
