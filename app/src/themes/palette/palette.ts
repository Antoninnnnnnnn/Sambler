// A palette = the three colours the person picks for a theme. Everything else
// (surfaces, text, borders, soft tints, charts…) is worked out from them in
// derive.ts, so any choice stays coherent and readable. Pure data, no DOM.
//
// Stored in `Settings.appearance`: `palettes` holds the active palette of each
// theme (absent: the theme's own colours), `savedPalettes` the named ones.

import type { AppearanceSettings, SavedPalette, ThemePalette } from "../../ipc/contract";
import { isThemeId, THEMES, type ThemeId } from "../registry";
import { luminance, parseHex } from "./color";

export type { SavedPalette, ThemePalette } from "../../ipc/contract";
export type PaletteRole = "base" | "accent" | "second";
export const PALETTE_ROLES: readonly PaletteRole[] = ["base", "accent", "second"];

/** Same limits as settings.rs. */
export const MAX_SAVED_PALETTES = 24;
export const MAX_PALETTE_NAME = 40;

export type ActivePalettes = Partial<Record<ThemeId, ThemePalette>>;

/** Dark or light is a property of the background the person chose. */
export function paletteScheme(palette: ThemePalette): "light" | "dark" {
  return luminance(palette.base) < 0.25 ? "dark" : "light";
}

export function samePalette(a: ThemePalette, b: ThemePalette): boolean {
  return a.base === b.base && a.accent === b.accent && a.second === b.second && Boolean(a.glow) === Boolean(b.glow);
}

/** Only the colours (drops the id and the name of a saved or built-in palette). */
export function colorsOf({ base, accent, second, glow }: ThemePalette): ThemePalette {
  return glow ? { base, accent, second, glow: true } : { base, accent, second };
}

/** The theme's own colours, where the wheel starts from. */
export function originalPalette(theme: ThemeId, scheme: "light" | "dark"): ThemePalette {
  const manifest = THEMES[theme];
  const [base, , , accent, second = accent] = manifest.swatches[scheme];
  return colorsOf({ base, accent, second, glow: manifest.canGlow });
}

function normalizePalette(value: unknown): ThemePalette | null {
  if (typeof value !== "object" || value === null) return null;
  const raw = value as Partial<ThemePalette>;
  const base = parseHex(raw.base);
  const accent = parseHex(raw.accent);
  const second = parseHex(raw.second);
  return base && accent && second ? colorsOf({ base, accent, second, glow: raw.glow === true }) : null;
}

export function normalizePalettes(value: AppearanceSettings["palettes"]): ActivePalettes {
  const palettes: ActivePalettes = {};
  for (const [theme, raw] of Object.entries(value ?? {})) {
    const palette = normalizePalette(raw);
    if (isThemeId(theme) && palette) palettes[theme] = palette;
  }
  return palettes;
}

export function normalizeSavedPalettes(value: AppearanceSettings["savedPalettes"]): SavedPalette[] {
  if (!Array.isArray(value)) return [];
  return value
    .flatMap((raw): SavedPalette[] => {
      const palette = normalizePalette(raw);
      const name = typeof raw?.name === "string" ? raw.name.trim().slice(0, MAX_PALETTE_NAME) : "";
      if (!palette || !name || !isThemeId(raw.theme) || typeof raw.id !== "string" || !raw.id) return [];
      return [{ id: raw.id, theme: raw.theme, name, ...palette }];
    })
    .slice(0, MAX_SAVED_PALETTES);
}
