// The floating bar's DOM & canvas mount, driven by a fake event source:
// states and levels only, no command, no dictated text.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { UiState } from "../ipc/contract";
import { uiState } from "../test/fakeBridge";
import { APPEARANCE_CACHE_KEY } from "../themes/appearance";
import { DEFAULT_THEME } from "../themes/registry";
import { mountOverlay, type OverlaySource } from "./bar";
import { FLASH_MS, INSERTED_FLASH_MS } from "./model";

function fakeSource(onCleared?: () => void) {
  let state: (value: UiState) => void = () => {};
  let level: (value: number) => void = () => {};
  const source: OverlaySource = {
    onState: (handler) => {
      state = handler;
    },
    onLevel: (handler) => {
      level = handler;
    },
    onCleared,
  };
  return { source, state: (value: UiState) => state(value), level: (value: number) => level(value) };
}

describe("floating bar", () => {
  let root: HTMLElement;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    root = document.createElement("div");
    root.id = "bar";
    document.body.appendChild(root);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
    root.remove();
  });

  it("stays hidden until a take starts", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    expect(root.dataset.kind).toBe("hidden");
    expect(root.querySelector("canvas.bar__canvas")).not.toBeNull();
    events.state(uiState({ lastOutcome: { kind: "inserted" } }));
    expect(root.dataset.kind).toBe("hidden");
  });

  it("listens with the Grains canvas and tracks elapsed time for reduced-motion fallback without 60 Hz --level DOM writes", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    events.state(uiState());
    events.state(uiState({ phase: { kind: "listening" }, take: 3, listeningMs: 2000 }));
    expect(root.dataset.kind).toBe("listening");
    expect(root.querySelector("canvas.bar__canvas")).not.toBeNull();
    expect(root.querySelector(".bar__timer")).toHaveTextContent("0:02");
    vi.advanceTimersByTime(5000);
    expect(root.querySelector(".bar__timer")).toHaveTextContent("0:07");
    events.level(0.6);
    expect(root.style.getPropertyValue("--level")).toBe("");
  });

  it("warns near the 5-minute limit", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    events.state(uiState({ phase: { kind: "listening" }, take: 3, listeningMs: 4.6 * 60_000 }));
    expect(root).toHaveAttribute("data-warn");
  });

  it("shows preparing, processing, then flashes outcomes and fades out", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    events.state(uiState({ phase: { kind: "preparing" }, take: 3 }));
    expect(root.dataset.kind).toBe("preparing");
    events.state(uiState({ phase: { kind: "listening" }, take: 3, listeningMs: 0 }));
    events.state(uiState({ phase: { kind: "finalizing" }, take: 3 }));
    expect(root.dataset.kind).toBe("finalizing");
    events.state(uiState({ lastOutcome: { kind: "kept-in-sambler", reason: { kind: "uncertain-target", reason: "terminal" } } }));
    expect(root.dataset.kind).toBe("outcome");
    expect(root.dataset.tone).toBe("info");
    expect(root.querySelector(".bar__label")).toHaveTextContent("Texte dans Sambler");
    vi.advanceTimersByTime(FLASH_MS - 10);
    expect(root.dataset.kind).toBe("outcome");
    vi.advanceTimersByTime(20);
    expect(root.dataset.kind).toBe("hidden");
    // The last words stay while the pill fades out.
    expect(root.querySelector(".bar__label")).toHaveTextContent("Texte dans Sambler");
  });

  it("never shows anything but fixed words", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    events.state(uiState({ phase: { kind: "listening" }, take: 1, listeningMs: 0 }));
    events.state(uiState({ lastOutcome: { kind: "no-text" } }));
    expect(root.textContent).toBe("Aucun texte");
  });

  it("does not rewrite the icon SVG or recreate the timer while staying in listening", () => {
    const events = fakeSource();
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    mountOverlay(root, events.source);
    const startedAt = Date.now() - 3000;
    events.state(uiState({ phase: { kind: "listening" }, take: 4, listeningMs: null, listeningStartedAtMs: startedAt }));
    expect(root.querySelector(".bar__timer")).toHaveTextContent("0:03");
    const svgBefore = root.querySelector(".bar__icon svg");
    expect(svgBefore).not.toBeNull();
    const intervalCount = setIntervalSpy.mock.calls.length;

    // Another state event for the exact same listening take must be a DOM no-op for the icon and clock interval.
    events.state(uiState({ phase: { kind: "listening" }, take: 4, listeningMs: null, listeningStartedAtMs: startedAt }));
    expect(root.querySelector(".bar__icon svg")).toBe(svgBefore);
    expect(setIntervalSpy.mock.calls.length).toBe(intervalCount);
    setIntervalSpy.mockRestore();
  });

  it("flashes a first-launch refusal and repeated identical refusals via outcomeSeq", () => {
    const events = fakeSource();
    mountOverlay(root, events.source);
    events.state(uiState({ lastOutcome: { kind: "refused", reason: { kind: "protected-field" } }, outcomeSeq: 1 }));
    expect(root.dataset.kind).toBe("outcome");
    expect(root.querySelector(".bar__label")).toHaveTextContent("Champ protégé");
    vi.advanceTimersByTime(FLASH_MS + 10);
    expect(root.dataset.kind).toBe("hidden");

    // Repeated identical refusal with incremented outcomeSeq flashes again.
    events.state(uiState({ lastOutcome: { kind: "refused", reason: { kind: "protected-field" } }, outcomeSeq: 2 }));
    expect(root.dataset.kind).toBe("outcome");
    expect(root.querySelector(".bar__label")).toHaveTextContent("Champ protégé");
  });
});

describe("floating bar theming & outcomes", () => {
  let root: HTMLElement;
  let page: HTMLElement;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    localStorage.clear();
    root = document.createElement("div");
    page = document.createElement("div");
    document.body.appendChild(root);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    localStorage.clear();
    root.remove();
  });

  it("wears the cached theme from the start, then the one from the state", () => {
    localStorage.setItem(APPEARANCE_CACHE_KEY, JSON.stringify({ theme: "doux-rond", colorScheme: "dark" }));
    const events = fakeSource();
    mountOverlay(root, events.source, page);
    expect(page.dataset).toMatchObject({ theme: "doux-rond", scheme: "dark" });
    events.state(uiState({ phase: { kind: "listening" }, take: 1, appearance: { theme: "verre-aurore", colorScheme: "light" } }));
    expect(page.dataset).toMatchObject({ theme: "verre-aurore", scheme: "light" });
    expect(root.dataset.kind).toBe("listening");
  });

  it("keeps its theme without appearance, and falls back for an unknown one", () => {
    localStorage.setItem(APPEARANCE_CACHE_KEY, JSON.stringify({ theme: "doux-rond", colorScheme: "light" }));
    const events = fakeSource();
    mountOverlay(root, events.source, page);
    events.state(uiState({ phase: { kind: "listening" }, take: 1, appearance: undefined }));
    expect(page.dataset.theme).toBe("doux-rond");
    events.state(uiState({ phase: { kind: "finalizing" }, take: 1, appearance: { theme: "neon", colorScheme: "dark" } }));
    expect(page.dataset).toMatchObject({ theme: DEFAULT_THEME, scheme: "dark" });
  });

  it("marks what an outcome means and expires inserted briskly", () => {
    const events = fakeSource();
    mountOverlay(root, events.source, page);
    events.state(uiState({ phase: { kind: "listening" }, take: 1, listeningMs: 0 }));
    events.state(uiState({ lastOutcome: { kind: "inserted" } }));
    expect(root.dataset).toMatchObject({ kind: "outcome", tone: "success", meaning: "inserted" });
    // While it fades out, the outcome keeps its semantic meaning.
    vi.advanceTimersByTime(INSERTED_FLASH_MS);
    expect(root.dataset).toMatchObject({ kind: "hidden", meaning: "inserted" });
    // A refusal while idle: a warning by severity, refused by meaning.
    events.state(uiState({ lastOutcome: { kind: "refused", reason: { kind: "protected-field" } } }));
    expect(root.dataset).toMatchObject({ kind: "outcome", tone: "warning", meaning: "refused" });
    events.state(uiState({ phase: { kind: "listening" }, take: 2, listeningMs: 0 }));
    expect(root.dataset.meaning).toBeUndefined();
    events.state(uiState({ lastOutcome: { kind: "kept-in-sambler", reason: { kind: "sambler-destination" } } }));
    expect(root.dataset.meaning).toBe("kept");
  });

  it("re-renders fallback label live when uiLanguage changes mid-take", () => {
    const events = fakeSource();
    mountOverlay(root, events.source, page);
    events.state(uiState({ phase: { kind: "listening" }, take: 1, listeningMs: 0, uiLanguage: "fr" }));
    expect(root.querySelector(".bar__label")).toHaveTextContent("Écoute");
    events.state(uiState({ phase: { kind: "listening" }, take: 1, listeningMs: 0, uiLanguage: "en" }));
    expect(root.querySelector(".bar__label")).toHaveTextContent("Listening");
    expect(page.lang).toBe("en");
    expect(root.style.getPropertyValue("--bar-flash-ms")).toBe(`${FLASH_MS}ms`);
  });

  it("stays still, clears stale data-sambler, and emits onCleared after a frame in reduced-motion and forced-colors modes", () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn((query: string) => ({
        matches: query === "(forced-colors: active)",
        addEventListener() {},
        removeEventListener() {},
      })),
    );
    const onCleared = vi.fn();
    const events = fakeSource(onCleared);
    mountOverlay(root, events.source, page);
    events.state(uiState({ phase: { kind: "listening" }, take: 1, destination: "sambler", listeningMs: 0 }));
    expect(root).toHaveAttribute("data-sambler");
    events.level(0.76);
    expect(root.style.getPropertyValue("--level")).toBe("");
    expect(root.querySelector(".bar__fallback")).not.toBeNull();
    events.state(uiState({ lastOutcome: { kind: "inserted" }, outcomeSeq: 1 }));
    expect(root).not.toHaveAttribute("data-sambler");
    vi.advanceTimersByTime(INSERTED_FLASH_MS);
    expect(root.dataset.kind).toBe("hidden");
    expect(onCleared).toHaveBeenCalledTimes(0);
    vi.advanceTimersByTime(32);
    expect(onCleared).toHaveBeenCalledTimes(1);
  });

  it("provides icons and fixed labels in the fallback for every outcome", () => {
    const events = fakeSource();
    mountOverlay(root, events.source, page);
    const outcomes = [
      [{ kind: "inserted" }, "inserted", "Inséré"],
      [{ kind: "copied-to-clipboard" }, "copied", "Copié — Ctrl+V"],
      [{ kind: "kept-in-sambler", reason: { kind: "sambler-destination" } }, "kept", "Texte dans Sambler"],
      [{ kind: "refused", reason: { kind: "protected-field" } }, "refused", "Champ protégé"],
      [{ kind: "refused", reason: { kind: "session-locked" } }, "refused", "Session verrouillée"],
      [{ kind: "refused", reason: { kind: "microphone", error: { kind: "access-denied" } } }, "error", "Micro bloqué par le système"],
      [{ kind: "no-text" }, "neutral", "Aucun texte"],
    ] as const;
    outcomes.forEach(([outcome, meaning, words], idx) => {
      events.state(uiState({ lastOutcome: outcome, outcomeSeq: idx + 1 }));
      expect(root.dataset).toMatchObject({ kind: "outcome", meaning });
      expect(root.querySelector(".bar__icon svg")).not.toBeNull();
      expect(root.querySelector(".bar__label")).toHaveTextContent(words);
    });
  });

  it("drives the Grains Obsidienne Canvas renderer across states and stops rAF once hidden", () => {
    const gradient = { addColorStop: vi.fn() };
    const ctx = {
      setTransform: vi.fn(),
      clearRect: vi.fn(),
      save: vi.fn(),
      restore: vi.fn(),
      translate: vi.fn(),
      scale: vi.fn(),
      beginPath: vi.fn(),
      roundRect: vi.fn(),
      clip: vi.fn(),
      moveTo: vi.fn(),
      lineTo: vi.fn(),
      fill: vi.fn(),
      stroke: vi.fn(),
      fillRect: vi.fn(),
      fillText: vi.fn(),
      createLinearGradient: vi.fn(() => gradient),
      measureText: vi.fn((text: string) => ({ width: text.length * 7 })),
      globalAlpha: 1,
      fillStyle: "",
      strokeStyle: "",
      lineWidth: 1,
      lineCap: "butt",
      lineJoin: "miter",
      shadowColor: "transparent",
      shadowBlur: 0,
      shadowOffsetY: 0,
      font: "",
      textBaseline: "alphabetic",
    };
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(ctx as unknown as CanvasRenderingContext2D);

    const onCleared = vi.fn();
    const events = fakeSource(onCleared);
    mountOverlay(root, events.source, page);
    events.state(uiState({ phase: { kind: "preparing" }, take: 1 }));
    vi.advanceTimersByTime(60);
    expect(ctx.roundRect).toHaveBeenCalled();

    events.state(uiState({ phase: { kind: "listening" }, take: 1, listeningMs: 0 }));
    events.level(0.7);
    vi.advanceTimersByTime(80);

    events.state(uiState({ phase: { kind: "finalizing" }, take: 1 }));
    vi.advanceTimersByTime(80);

    events.state(uiState({ lastOutcome: { kind: "inserted" }, outcomeSeq: 1 }));
    vi.advanceTimersByTime(250);
    // Checkmark draws a stroke without rendering text for inserted.
    expect(ctx.stroke).toHaveBeenCalled();
    expect(ctx.fillText).not.toHaveBeenCalled();

    // Copied-to-clipboard draws BOTH the green checkmark stroke AND the crisp "Copié — Ctrl+V" label.
    events.state(uiState({ lastOutcome: { kind: "copied-to-clipboard" }, outcomeSeq: 2 }));
    vi.advanceTimersByTime(300);
    expect(ctx.fillText).toHaveBeenCalledWith("Copié — Ctrl+V", expect.any(Number), expect.any(Number));
    expect(onCleared).not.toHaveBeenCalled();

    // Expire and allow springs to settle cleanly into hidden + 1 rAF for onCleared.
    vi.advanceTimersByTime(FLASH_MS + 900);
    expect(root.dataset.kind).toBe("hidden");
    expect(onCleared).toHaveBeenCalledTimes(1);
    const callsAfterSettled = ctx.clearRect.mock.calls.length;
    vi.advanceTimersByTime(500);
    expect(ctx.clearRect.mock.calls.length).toBe(callsAfterSettled);
  });
});
