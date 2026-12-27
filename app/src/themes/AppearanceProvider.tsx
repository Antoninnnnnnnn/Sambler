// React side of the appearance (appearance.ts does the DOM work). The source
// of truth is `Settings.appearance`, read and saved through the settings
// store (save_settings, one change at a time, rolled back if refused). Every
// applied value is also cached for the next first paint. When the native side
// predates themes (no `appearance` field), the choice lives in that cache
// only and still applies. « Système » follows the system scheme live.
//
// A palette being picked (`setPalette(…, { live: true })`) is drawn at once
// and saved when the hand rests, so dragging on the wheel never queues dozens
// of writes.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { CommandError } from "../ipc/contract";
import { useSettings } from "../state/settings";
import {
  applyAppearance,
  cacheAppearance,
  normalizeAppearance,
  readCachedAppearance,
  resolveScheme,
  watchSystemScheme,
  type Appearance,
  type Scheme,
} from "./appearance";
import {
  colorsOf,
  MAX_PALETTE_NAME,
  MAX_SAVED_PALETTES,
  type SavedPalette,
  type ThemePalette,
} from "./palette/palette";
import { THEMES, type ThemeId, type ThemeManifest } from "./registry";
import { reveal } from "./reveal";

/** A colour still moving is saved once it has rested this long. */
export const PALETTE_REST_MS = 300;

export interface AppearanceStore {
  /** The person's choice: theme and Système / Clair / Sombre. */
  appearance: Appearance;
  /** The scheme actually shown (« Système » resolved). */
  scheme: Scheme;
  manifest: ThemeManifest;
  /** False when the native settings cannot keep it (older native side): this PC's cache only. */
  persisted: boolean;
  /** Why the last change was refused (it was rolled back), if it was. */
  error: CommandError | undefined;
  /** Applies at once; resolves `false` if the native side refused it. */
  setAppearance: (change: Partial<Pick<Appearance, "theme" | "colorScheme">>) => Promise<boolean>;
  /** Colours worn by the active theme, or null for its own. */
  palette: ThemePalette | null;
  /** Null: back to the theme's own colours. `live`: still being picked. */
  setPalette: (palette: ThemePalette | null, options?: { live?: boolean }) => void;
  /** Palettes named by the person for the active theme. */
  savedPalettes: readonly SavedPalette[];
  /** False once the limit is reached, all themes together. */
  canSavePalette: boolean;
  /** Names the colours of the active theme, wears them, and returns the created palette id. */
  savePalette: (name: string, palette: ThemePalette) => string | null;
  deletePalette: (id: string) => void;
}

type Patch = (appearance: Appearance) => Appearance;

const wearing =
  (theme: ThemeId, palette: ThemePalette | null): Patch =>
  (appearance) => {
    const { [theme]: _previous, ...others } = appearance.palettes ?? {};
    return { ...appearance, palettes: palette ? { ...others, [theme]: colorsOf(palette) } : others };
  };

const AppearanceContext = createContext<AppearanceStore | null>(null);
/** Apart, so that the decor does not render again at each step of a drag. */
const ThemeContext = createContext<ThemeId | null>(null);

/** Must sit inside <SettingsProvider>. */
export function AppearanceProvider({ children }: { children: ReactNode }) {
  const { settings, update, errors } = useSettings();
  const [local, setLocal] = useState<Appearance>(readCachedAppearance);
  const native = settings?.appearance;
  const persisted = native != null;
  // Every save returns a new settings object: compare by content, so that an
  // unrelated setting never re-applies the appearance.
  const nativeKey = JSON.stringify(native ?? null);
  const [draft, setDraft] = useState<{ theme: ThemeId; palette: ThemePalette } | null>(null);
  const draftRef = useRef(draft);
  const restTimer = useRef<number | undefined>(undefined);

  const stored = useMemo<Appearance>(
    () => (persisted ? normalizeAppearance(JSON.parse(nativeKey)) : local),
    [persisted, nativeKey, local],
  );
  const appearance = useMemo<Appearance>(
    () => (draft ? wearing(draft.theme, draft.palette)(stored) : stored),
    [draft, stored],
  );
  const [scheme, setScheme] = useState<Scheme>(() => resolveScheme(appearance.colorScheme));

  // Before paint, so a change never shows one frame of the previous theme.
  useLayoutEffect(() => {
    setScheme(applyAppearance(appearance));
  }, [appearance]);
  useEffect(() => cacheAppearance(stored), [stored]);

  // While a colour moves, every control would otherwise fade towards a value
  // that has already changed (base.css turns the transitions off).
  const picking = draft !== null;
  useLayoutEffect(() => {
    document.documentElement.toggleAttribute("data-picking", picking);
  }, [picking]);

  useEffect(() => {
    if (appearance.colorScheme !== "system") return;
    return watchSystemScheme(() => setScheme(applyAppearance(appearance)));
  }, [appearance]);

  const save = useCallback(
    async (patch: Patch) => {
      setLocal((current) => normalizeAppearance(patch(current)));
      if (!persisted) return true;
      return update("appearance", (s) => ({
        ...s,
        appearance: normalizeAppearance(patch(normalizeAppearance(s.appearance))),
      }));
    },
    [persisted, update],
  );

  /** Saves the colours being picked, if any. Always before another change. */
  const settle = useCallback(() => {
    window.clearTimeout(restTimer.current);
    const pending = draftRef.current;
    if (!pending) return;
    draftRef.current = null;
    setDraft(null);
    void save(wearing(pending.theme, pending.palette));
  }, [save]);

  // The window may go away mid-drag: keep what was on screen.
  const settleRef = useRef(settle);
  settleRef.current = settle;
  useEffect(() => {
    const flush = () => settleRef.current();
    window.addEventListener("pagehide", flush);
    return () => {
      window.removeEventListener("pagehide", flush);
      flush();
    };
  }, []);

  const setAppearance = useCallback<AppearanceStore["setAppearance"]>(
    (change) =>
      new Promise((resolve) => {
        const apply = () => {
          settle();
          resolve(save((current) => ({ ...current, ...change })));
        };
        const visible =
          (change.theme ?? appearance.theme) !== appearance.theme ||
          (change.colorScheme !== undefined && resolveScheme(change.colorScheme) !== scheme);
        if (visible) reveal(apply);
        else apply();
      }),
    [save, settle, appearance.theme, scheme],
  );

  const theme = appearance.theme;
  const setPalette = useCallback<AppearanceStore["setPalette"]>(
    (palette, options) => {
      window.clearTimeout(restTimer.current);
      if (palette && options?.live) {
        draftRef.current = { theme, palette: colorsOf(palette) };
        setDraft(draftRef.current);
        restTimer.current = window.setTimeout(() => settleRef.current(), PALETTE_REST_MS);
        return;
      }
      // Replaces the colours being picked, which were never saved.
      draftRef.current = null;
      setDraft(null);
      void save(wearing(theme, palette));
    },
    [save, theme],
  );

  const savePalette = useCallback<AppearanceStore["savePalette"]>(
    (name, palette) => {
      const label = name.trim().slice(0, MAX_PALETTE_NAME);
      if (!label) return null;
      window.clearTimeout(restTimer.current);
      draftRef.current = null;
      setDraft(null);
      const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
      const entry: SavedPalette = { id, theme, name: label, ...colorsOf(palette) };
      void save((current) => ({
        ...wearing(theme, palette)(current),
        savedPalettes: [...(current.savedPalettes ?? []), entry].slice(0, MAX_SAVED_PALETTES),
      }));
      return id;
    },
    [save, theme],
  );

  const deletePalette = useCallback(
    (id: string) => {
      settle();
      void save((current) => ({
        ...current,
        savedPalettes: current.savedPalettes?.filter((palette) => palette.id !== id),
      }));
    },
    [save, settle],
  );

  const allSaved = appearance.savedPalettes;
  const savedPalettes = useMemo(() => (allSaved ?? []).filter((palette) => palette.theme === theme), [allSaved, theme]);

  const store = useMemo<AppearanceStore>(
    () => ({
      appearance,
      scheme,
      manifest: THEMES[appearance.theme],
      persisted,
      error: errors.appearance,
      setAppearance,
      palette: appearance.palettes?.[appearance.theme] ?? null,
      setPalette,
      savedPalettes,
      canSavePalette: (allSaved?.length ?? 0) < MAX_SAVED_PALETTES,
      savePalette,
      deletePalette,
    }),
    [
      appearance,
      scheme,
      persisted,
      errors.appearance,
      setAppearance,
      setPalette,
      savedPalettes,
      allSaved,
      savePalette,
      deletePalette,
    ],
  );
  return (
    <AppearanceContext.Provider value={store}>
      <ThemeContext.Provider value={theme}>{children}</ThemeContext.Provider>
    </AppearanceContext.Provider>
  );
}

export function useAppearance(): AppearanceStore {
  const store = useContext(AppearanceContext);
  if (!store) throw new Error("useAppearance must be used inside <AppearanceProvider>");
  return store;
}

/** The active theme, or null outside the provider (theme slots render nothing then). */
export function useActiveTheme() {
  return useContext(ThemeContext);
}
