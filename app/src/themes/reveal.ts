// The new theme opens in a circle from the control that chose it, instead of
// replacing the old one in a single frame. View Transitions API: without it
// (older WebKit), or with reduced motion, the change is immediate.

import { flushSync } from "react-dom";

const REVEAL_MS = 520;

let running: ViewTransition | null = null;

function motionReduced(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** Runs `change` (React state updates that apply the appearance) once. */
export function reveal(change: () => void): void {
  if (typeof document.startViewTransition !== "function" || document.hidden || motionReduced()) {
    change();
    return;
  }
  const root = document.documentElement;
  const chosen = document.activeElement?.closest("label");
  const box = chosen?.getBoundingClientRect();
  const x = box ? box.left + box.width / 2 : window.innerWidth / 2;
  const y = box ? box.top + box.height / 2 : window.innerHeight / 2;
  const radius = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y));

  // The new picture must show the final colours, not controls fading to them.
  root.setAttribute("data-revealing", "");
  const transition = (running = document.startViewTransition(() => {
    flushSync(change);
    // Another theme has another layout: keep the choice in view.
    chosen?.scrollIntoView({ block: "nearest" });
  }));
  transition.ready
    .then(() => {
      root.animate(
        { clipPath: [`circle(0 at ${x}px ${y}px)`, `circle(${radius}px at ${x}px ${y}px)`] },
        { duration: REVEAL_MS, easing: "cubic-bezier(0.4, 0, 0.2, 1)", pseudoElement: "::view-transition-new(root)" },
      );
    })
    // Skipped by a newer change: that one plays instead.
    .catch(() => undefined);
  void transition.finished
    .catch(() => undefined)
    .then(() => {
      if (running === transition) root.removeAttribute("data-revealing");
    });
}
