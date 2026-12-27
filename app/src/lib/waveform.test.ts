import { afterEach, describe, expect, it, vi } from "vitest";
import { createWaveform, speechLevel } from "./waveform";

function scaleYOf(bar: HTMLElement): number {
  const match = /scaleY\(([0-9.]+)\)/.exec(bar.style.transform);
  return match ? Number(match[1]) : Number.NaN;
}

/** Drive a waveform with a synthetic rAF clock at a fixed frame interval `dtMs`. */
function simulateWaveform(dtMs: number, phases: { durationMs: number; level: number }[], count = 9): number[] {
  let now = 0;
  let nextId = 1;
  const callbacks = new Map<number, FrameRequestCallback>();
  vi.spyOn(performance, "now").mockImplementation(() => now);
  vi.stubGlobal(
    "requestAnimationFrame",
    vi.fn((cb: FrameRequestCallback) => {
      const id = nextId++;
      callbacks.set(id, cb);
      return id;
    }),
  );
  vi.stubGlobal(
    "cancelAnimationFrame",
    vi.fn((id: number) => {
      callbacks.delete(id);
    }),
  );

  const root = document.createElement("div");
  const wave = createWaveform(root, count, false);
  for (const phase of phases) {
    wave.push(phase.level);
    const steps = Math.round(phase.durationMs / dtMs);
    for (let step = 0; step < steps; step += 1) {
      now += dtMs;
      const pending = [...callbacks.entries()];
      callbacks.clear();
      for (const [, cb] of pending) cb(now);
    }
  }
  const values = Array.from(root.children).map((el) => scaleYOf(el as HTMLElement));
  wave.destroy();
  return values;
}

describe("voice bars", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("rests on room noise, lifts softly above 0.16, and fills with speech", () => {
    expect(speechLevel(0)).toBe(0);
    expect(speechLevel(0.16)).toBe(0); // silence / room noise floor (~−50 dBFS)
    expect(speechLevel(0.25)).toBeGreaterThan(0.05); // quiet/moderate mic responds smoothly
    expect(speechLevel(0.25)).toBeLessThan(0.15);
    expect(speechLevel(0.5)).toBeGreaterThan(0.4); // about −30 dBFS
    expect(speechLevel(0.52).toFixed(2)).toBe("0.50");
    expect(speechLevel(0.76)).toBe(1);
    expect(speechLevel(0.85)).toBe(1);
    expect(speechLevel(Number.NaN)).toBe(0);
  });

  it("creates its bars and records the latest level", () => {
    const root = document.createElement("div");
    const wave = createWaveform(root, 9, false);
    expect(root.children).toHaveLength(9);
    wave.push(0.75);
    expect(root.dataset.level).toBe("0.75");
    wave.reset();
    expect(root.dataset.level).toBe("0.00");
    for (const bar of Array.from(root.children) as HTMLElement[]) expect(bar.style.transform).toBe("scaleY(0.16)");
    wave.destroy();
  });

  it("does not move with reduced motion", () => {
    const root = document.createElement("div");
    const wave = createWaveform(root, 5, true);
    wave.push(0.9);
    for (const bar of Array.from(root.children) as HTMLElement[]) expect(bar.style.transform).toBe("scaleY(0.16)");
    wave.destroy();
  });

  it("produces framerate-independent motion across 60 Hz, 120 Hz and 240 Hz", () => {
    const attack60 = simulateWaveform(16.667, [{ durationMs: 100, level: 0.72 }]);
    const attack120 = simulateWaveform(8.333, [{ durationMs: 100, level: 0.72 }]);
    const attack240 = simulateWaveform(4.167, [{ durationMs: 100, level: 0.72 }]);

    // Center bar (index 4) and neighbors match closely regardless of refresh rate.
    expect(attack60[4]).toBeGreaterThan(0.75);
    expect(Math.abs(attack60[4] - attack120[4])).toBeLessThan(0.01);
    expect(Math.abs(attack60[4] - attack240[4])).toBeLessThan(0.01);
    for (let i = 0; i < attack60.length; i += 1) {
      expect(Math.abs(attack60[i] - attack120[i])).toBeLessThan(0.04);
      expect(Math.abs(attack120[i] - attack240[i])).toBeLessThan(0.03);
    }

    // Release decay is also framerate-independent across 60 / 120 / 240 Hz.
    const decay60 = simulateWaveform(16.667, [
      { durationMs: 150, level: 0.76 },
      { durationMs: 100, level: 0 },
    ]);
    const decay120 = simulateWaveform(8.333, [
      { durationMs: 150, level: 0.76 },
      { durationMs: 100, level: 0 },
    ]);
    const decay240 = simulateWaveform(4.167, [
      { durationMs: 150, level: 0.76 },
      { durationMs: 100, level: 0 },
    ]);
    expect(Math.abs(decay60[4] - decay120[4])).toBeLessThan(0.015);
    expect(Math.abs(decay60[4] - decay240[4])).toBeLessThan(0.015);
  });

  it("clamps large frame jumps (e.g. tab switch) without exploding", () => {
    const jumped = simulateWaveform(5000, [{ durationMs: 5000, level: 0.8 }]);
    for (const value of jumped) {
      expect(Number.isFinite(value)).toBe(true);
      expect(value).toBeGreaterThanOrEqual(0.16);
      expect(value).toBeLessThanOrEqual(1);
    }
  });
});
