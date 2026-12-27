// Entry of the floating dictation bar (overlay.html): a transparent,
// click-through, never-focused window that Rust shows at the bottom of the
// active screen. Its capability allows events only: it listens to
// `sambler://state` and `sambler://level`, calls no command and never
// receives dictated text. No framework, to keep it light.

import { emit, listen } from "@tauri-apps/api/event";
import { EVENT_LEVEL, EVENT_OVERLAY_CLEARED, EVENT_OVERLAY_READY, EVENT_STATE, type UiState } from "../ipc/contract";
import { mountOverlay, type OverlaySource } from "./bar";
// Fonts + minimal obsidian bar styles.
import "../themes/verre-aurore/fonts.css";
import "./overlay.css";

async function start() {
  const root = document.getElementById("bar");
  if (!root) return;
  // DEV PREVIEW ONLY (plain browser on `npm run dev`): `import.meta.env.DEV`
  // is a compile-time constant, so production builds drop this branch.
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) {
    const preview = await import("../dev/overlayPreview");
    mountOverlay(root, preview.installOverlayPreview());
    return;
  }
  const subscribed: Promise<unknown>[] = [];
  const tauriSource: OverlaySource = {
    onState: (handler) => {
      subscribed.push(listen<UiState>(EVENT_STATE, (event) => handler(event.payload)));
    },
    onLevel: (handler) => {
      subscribed.push(listen<number>(EVENT_LEVEL, (event) => handler(event.payload)));
    },
    onCleared: () => {
      void emit(EVENT_OVERLAY_CLEARED);
    },
  };
  mountOverlay(root, tauriSource);
  await Promise.all(subscribed);
  await emit(EVENT_OVERLAY_READY);
}

void start();
