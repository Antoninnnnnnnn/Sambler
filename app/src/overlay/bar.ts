// Draws the floating dictation bar ("Grains Obsidienne" with Micro-Matrix 11
// preparing line) from state and level events. Plain DOM + HiDPI Canvas 2D
// springs; nothing here calls a command or receives dictated text.
// Under `prefers-reduced-motion: reduce` or `forced-colors: active`, CSS swaps
// to the static pill fallback automatically.

import type { Locale } from "../i18n/locale";
import type { UiState } from "../ipc/contract";
import { prefersReducedMotion } from "../lib/waveform";
import { createGrainsRenderer } from "./grains";
import {
  clock,
  expire,
  FLASH_MS,
  HIDDEN,
  LIMIT_WARNING_MS,
  nextView,
  outcomeMeaning,
  OVERLAY_PHASE_LABELS,
  type FlashIcon,
  type OutcomeMeaning,
  type OverlayView,
} from "./model";
import { followAppearance } from "./theme";

export interface OverlaySource {
  onState(handler: (state: UiState) => void): void;
  onLevel(handler: (level: number) => void): void;
  /** Called once the overlay has faded out and cleared its canvas (or hidden in still mode). */
  onCleared?: () => void;
}

function prefersForcedColors(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(forced-colors: active)").matches;
}

const SVG = (body: string) =>
  `<svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">${body}</svg>`;

const ICONS: Record<FlashIcon | "mic" | "dots", string> = {
  mic: SVG('<rect x="9" y="3" width="6" height="11" rx="3" fill="currentColor" stroke="none"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5v3.5"/>'),
  dots: SVG('<circle cx="6" cy="12" r="1.4" fill="currentColor"/><circle cx="12" cy="12" r="1.4" fill="currentColor"/><circle cx="18" cy="12" r="1.4" fill="currentColor"/>'),
  check: SVG('<path d="M5 12.5l4.5 4.5L19 7.5"/>'),
  inbox: SVG('<path d="M4 13.5l2.2-7.2A1.5 1.5 0 0 1 7.6 5.2h8.8a1.5 1.5 0 0 1 1.4 1.1l2.2 7.2V18a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 4 18z"/><path d="M4 13.5h4.5l1 2h5l1-2H20"/>'),
  empty: SVG('<circle cx="12" cy="12" r="8.5"/><path d="M8.5 12h7"/>'),
  cancel: SVG('<circle cx="12" cy="12" r="8.5"/><path d="M9.5 9.5l5 5M14.5 9.5l-5 5"/>'),
  warning: SVG('<path d="M10.3 4.4a2 2 0 0 1 3.4 0l7 12.1a2 2 0 0 1-1.7 3H5a2 2 0 0 1-1.7-3z"/><path d="M12 9.5v4"/><circle cx="12" cy="16.6" r="0.6" fill="currentColor"/>'),
  error: SVG('<path d="M8.4 3.5h7.2l4.9 4.9v7.2l-4.9 4.9H8.4l-4.9-4.9V8.4z"/><path d="M9.4 9.4l5.2 5.2M14.6 9.4l-5.2 5.2"/>'),
  lock: SVG('<rect x="5" y="10.5" width="14" height="10" rx="2.5"/><path d="M8.5 10.5V7.5a3.5 3.5 0 0 1 7 0v3"/>'),
  "mic-off": SVG('<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5v3.5M4.5 4.5l15 15"/>'),
};

const LIMIT_MS = 5 * 60_000;

/**
 * `page` gets `data-theme` and `data-scheme`: the cached appearance at once,
 * then the one carried by each state event.
 */
export function mountOverlay(root: HTMLElement, source: OverlaySource, page: HTMLElement = document.documentElement): void {
  const followTheme = followAppearance(page);
  root.innerHTML =
    '<canvas class="bar__canvas" aria-hidden="true"></canvas>' +
    '<div class="bar__pill bar__fallback">' +
    '<span class="bar__icon"><span class="bar__glyph"></span></span>' +
    '<span class="bar__label"></span><span class="bar__timer"></span>' +
    "</div>";

  const canvas = root.querySelector<HTMLCanvasElement>(".bar__canvas")!;
  const glyph = root.querySelector<HTMLElement>(".bar__glyph")!;
  const label = root.querySelector<HTMLElement>(".bar__label")!;
  const timer = root.querySelector<HTMLElement>(".bar__timer")!;
  const still = prefersReducedMotion() || prefersForcedColors();

  let view: OverlayView = HIDDEN;
  let shown: OverlayView = HIDDEN;
  let rendered = false;
  let previous: UiState | null = null;
  let locale: Locale = "fr";
  let renderedLocale: Locale = "fr";
  let meaning: OutcomeMeaning | null = null;
  let tick = 0;
  let expiry = 0;

  const notifyClearedAfterFrame = () => {
    if (!source.onCleared) return;
    if (typeof window.requestAnimationFrame === "function") {
      window.requestAnimationFrame(() => {
        if (view.kind === "hidden") source.onCleared?.();
      });
    } else if (view.kind === "hidden") {
      source.onCleared();
    }
  };

  const grains = createGrainsRenderer(canvas, still, notifyClearedAfterFrame);
  root.style.setProperty("--bar-flash-ms", `${FLASH_MS}ms`);

  let lastIcon = "";
  let lastLabel = "";
  let lastTone: string | undefined;
  let lastMeaning: OutcomeMeaning | undefined;
  let lastClock = "";
  let lastWarn = false;

  const paintClock = () => {
    if (view.kind !== "listening") return;
    const elapsed = Date.now() - view.startedAt;
    const formatted = clock(Math.min(elapsed, LIMIT_MS));
    if (formatted !== lastClock) {
      timer.textContent = formatted;
      lastClock = formatted;
    }
    const nextWarn = elapsed >= LIMIT_WARNING_MS;
    if (nextWarn !== lastWarn) {
      lastWarn = nextWarn;
      root.toggleAttribute("data-warn", nextWarn);
      grains.setState({ state: "listening", warn: nextWarn });
    }
  };

  const setContent = (svg: string, text: string, tone?: string, sense?: OutcomeMeaning) => {
    if (svg !== lastIcon) {
      glyph.innerHTML = svg;
      lastIcon = svg;
    }
    if (text !== lastLabel) {
      label.textContent = text;
      lastLabel = text;
    }
    if (tone !== lastTone) {
      if (tone) root.dataset.tone = tone;
      else delete root.dataset.tone;
      lastTone = tone;
    }
    if (sense !== lastMeaning) {
      if (sense) root.dataset.meaning = sense;
      else delete root.dataset.meaning;
      lastMeaning = sense;
    }
  };

  const render = () => {
    const localeChanged = locale !== renderedLocale;
    if (rendered && view === shown && !localeChanged) return;
    const prevShown = shown;
    const sameListeningTake =
      rendered && prevShown.kind === "listening" && view.kind === "listening" && prevShown.take === view.take;
    rendered = true;
    shown = view;
    renderedLocale = locale;

    if (sameListeningTake && view.kind === "listening") {
      if (localeChanged) setContent(ICONS.mic, OVERLAY_PHASE_LABELS[locale].listening);
      root.toggleAttribute("data-sambler", view.toSambler);
      paintClock();
      return;
    }

    root.dataset.kind = view.kind;
    if (tick) {
      window.clearInterval(tick);
      tick = 0;
    }
    if (expiry) {
      window.clearTimeout(expiry);
      expiry = 0;
    }
    if (view.kind !== "listening") {
      root.removeAttribute("data-sambler");
      if (lastClock !== "") {
        timer.textContent = "";
        lastClock = "";
      }
      if (lastWarn) {
        lastWarn = false;
        root.removeAttribute("data-warn");
      }
    }
    switch (view.kind) {
      case "hidden":
        // Keep the last fallback text while fading out; Canvas springs smoothly to 0.
        grains.setState({ state: "hidden" });
        if (prevShown.kind !== "hidden" && !grains.active) {
          notifyClearedAfterFrame();
        }
        return;
      case "preparing":
        setContent(ICONS.mic, OVERLAY_PHASE_LABELS[locale].preparing);
        grains.setState({ state: "preparing" });
        return;
      case "listening":
        setContent(ICONS.mic, OVERLAY_PHASE_LABELS[locale].listening);
        root.toggleAttribute("data-sambler", view.toSambler);
        paintClock();
        grains.setState({ state: "listening", warn: lastWarn });
        tick = window.setInterval(paintClock, 250);
        return;
      case "finalizing":
        setContent(ICONS.dots, OVERLAY_PHASE_LABELS[locale].finalizing);
        grains.setState({ state: "finalizing" });
        return;
      case "outcome": {
        setContent(ICONS[view.flash.icon], view.flash.label, view.flash.tone, meaning ?? undefined);
        grains.setState({
          state: "outcome",
          meaning: meaning ?? "neutral",
          label: view.flash.label,
        });
        const until = view.until;
        expiry = window.setTimeout(() => {
          view = expire(view, Math.max(Date.now(), until));
          render();
        }, Math.max(0, until - Date.now()));
        return;
      }
    }
  };

  source.onState((next) => {
    followTheme(next);
    if (next.uiLanguage && next.uiLanguage !== locale) {
      locale = next.uiLanguage;
      page.lang = locale;
    }
    const before = view;
    view = nextView(view, previous, next, Date.now());
    if (view.kind === "outcome" && view !== before && next.lastOutcome) meaning = outcomeMeaning(next.lastOutcome);
    previous = next;
    render();
  });
  source.onLevel((level) => {
    if (view.kind !== "listening") return;
    grains.pushLevel(level);
  });
  render();
}
