// Ready-made palettes, per theme, after « Original » (the theme's own colours):
// three, clearly different from each other. The wheel does the rest.

import type { Locale } from "../../i18n/locale";
import type { ThemeId } from "../registry";
import type { ThemePalette } from "./palette";

export interface PalettePreset extends ThemePalette {
  id: string;
  name: string;
}

export const PALETTE_PRESETS: Record<ThemeId, readonly PalettePreset[]> = {
  "doux-rond": [
    { id: "noir-ambre", name: "Noir et ambre", base: "#070708", accent: "#f5be6b", second: "#d4a86a" },
    { id: "graphite-menthe", name: "Graphite et menthe", base: "#101316", accent: "#72e3b8", second: "#74c9f5" },
    { id: "charbon-rose", name: "Charbon et rose", base: "#121012", accent: "#f7a1be", second: "#d7a4f0" },
  ],
  "verre-aurore": [
    { id: "noir-monochrome", name: "Noir monochrome", base: "#050506", accent: "#f4f4f6", second: "#9a9aa4" },
    { id: "noir-emeraude", name: "Noir et émeraude", base: "#090c0b", accent: "#5eead4", second: "#a3e6b4" },
    { id: "ardoise-lavande", name: "Ardoise et lavande", base: "#0e0e13", accent: "#b49bff", second: "#f0a6ca" },
  ],
  obsidienne: [
    { id: "papier-encre", name: "Papier et encre", base: "#f6f1e7", accent: "#1b1814", second: "#b8431a" },
    { id: "ardoise-craie", name: "Ardoise et craie", base: "#11161c", accent: "#e8edf2", second: "#6cb6e8" },
    { id: "bordeaux-ivoire", name: "Bordeaux et ivoire", base: "#1a0b10", accent: "#f3e9dc", second: "#f0788c" },
  ],
};

export const PALETTE_PRESET_NAMES_EN: Record<string, string> = {
  "noir-ambre": "Black & amber",
  "graphite-menthe": "Graphite & mint",
  "charbon-rose": "Charcoal & rose",
  "noir-monochrome": "Monochrome black",
  "noir-emeraude": "Black & emerald",
  "ardoise-lavande": "Slate & lavender",
  "papier-encre": "Paper & ink",
  "ardoise-craie": "Slate & chalk",
  "bordeaux-ivoire": "Burgundy & ivory",
};

export function palettePresetName(preset: PalettePreset, locale: Locale = "fr"): string {
  return locale === "en" ? (PALETTE_PRESET_NAMES_EN[preset.id] ?? preset.name) : preset.name;
}
