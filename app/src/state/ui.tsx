// Text-free UI state: `get_state` once, then `sambler://state` events.

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useBridge } from "../ipc/bridge";
import { EVENT_STATE, type UiState } from "../ipc/contract";

interface UiStore {
  state: UiState | null;
  /** `get_state` failed and no event arrived. */
  failed: boolean;
  /**
   * Run a command that returns a `UiState`. Its result is applied only if no
   * state event arrived meanwhile: events are emitted on every change, so a
   * newer event always wins over an older command reply.
   */
  run: (command: () => Promise<UiState>) => Promise<UiState>;
}

const UiContext = createContext<UiStore | null>(null);

function sameUiState(a: UiState | null, b: UiState): boolean {
  if (a === b) return true;
  if (!a) return false;
  if (
    a.phase.kind !== b.phase.kind ||
    a.take !== b.take ||
    a.destination !== b.destination ||
    a.availability.kind !== b.availability.kind ||
    (a.availability.kind === "unavailable" &&
      b.availability.kind === "unavailable" &&
      a.availability.reason !== b.availability.reason) ||
    a.outcomeSeq !== b.outcomeSeq ||
    a.listeningMs !== b.listeningMs ||
    a.listeningStartedAtMs !== b.listeningStartedAtMs ||
    a.gesture !== b.gesture ||
    a.shortcut !== b.shortcut ||
    a.recentCount !== b.recentCount
  ) {
    return false;
  }
  if (a.draft !== b.draft) {
    if (
      !a.draft ||
      !b.draft ||
      a.draft.take !== b.draft.take ||
      a.draft.createdAtMs !== b.draft.createdAtMs ||
      a.draft.expiresAtMs !== b.draft.expiresAtMs ||
      a.draft.complete !== b.draft.complete
    ) {
      return false;
    }
  }
  if (a.appearance !== b.appearance) {
    if (
      !a.appearance ||
      !b.appearance ||
      a.appearance.theme !== b.appearance.theme ||
      a.appearance.colorScheme !== b.appearance.colorScheme
    ) {
      return false;
    }
  }
  if (a.lastOutcome !== b.lastOutcome) {
    if (JSON.stringify(a.lastOutcome) !== JSON.stringify(b.lastOutcome)) return false;
  }
  return true;
}

export function UiStateProvider({ children }: { children: ReactNode }) {
  const bridge = useBridge();
  const [state, setState] = useState<UiState | null>(null);
  const [failed, setFailed] = useState(false);
  const eventCount = useRef(0);

  const applyState = useCallback((next: UiState) => {
    setState((current) => (sameUiState(current, next) ? current : next));
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    bridge
      .listen(EVENT_STATE, (next) => {
        if (disposed) return;
        eventCount.current += 1;
        applyState(next);
        setFailed(false);
      })
      .then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        unlisten = stop;
        // Ask for the current state only once the listener is in place.
        const seen = eventCount.current;
        return bridge.invoke("get_state").then((initial) => {
          if (!disposed && eventCount.current === seen) applyState(initial);
        });
      })
      .catch(() => {
        if (!disposed) setFailed(true);
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [bridge, applyState]);

  const run = useCallback(
    async (command: () => Promise<UiState>) => {
      const seen = eventCount.current;
      const next = await command();
      if (eventCount.current === seen) applyState(next);
      return next;
    },
    [applyState],
  );

  const store = useMemo(() => ({ state, failed, run }), [state, failed, run]);
  return <UiContext.Provider value={store}>{children}</UiContext.Provider>;
}

export function useUiStore(): UiStore {
  const store = useContext(UiContext);
  if (!store) throw new Error("useUiStore must be used inside <UiStateProvider>");
  return store;
}

/** The loaded state; components using it render under the App's loading gate. */
export function useUiState(): UiState {
  const { state } = useUiStore();
  if (!state) throw new Error("UiState not loaded yet");
  return state;
}
