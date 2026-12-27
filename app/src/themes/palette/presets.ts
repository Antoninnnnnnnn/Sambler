// Ready-made palettes, per theme, after « Original » (the theme's own colours).

import type { Locale } from "../../i18n/locale";
import type { ThemeId } from "../registry";
import type { ThemePalette } from "./palette";

export interface PalettePreset extends ThemePalette {
  id: string;
  name: string;
}

export const PALETTE_PRESETS: Record<ThemeId, readonly PalettePreset[]> = {
  "doux-rond": [
    { id: "noir-obsidienne", name: "Noir obsidienne", base: "#0e0e11", accent: "#ffad8e", second: "#a795ff" },
    { id: "noir-ambre", name: "Noir et ambre", base: "#070708", accent: "#f5be6b", second: "#d4a86a" },
    { id: "graphite-menthe", name: "Graphite et menthe", base: "#101316", accent: "#72e3b8", second: "#74c9f5" },
    { id: "charbon-rose", name: "Charbon et rose", base: "#121012", accent: "#f7a1be", second: "#d7a4f0" },
    { id: "foret-nocturne", name: "Forêt nocturne", base: "#0d1613", accent: "#f5ae84", second: "#86dbb7" },
    { id: "espresso-creme", name: "Espresso et crème", base: "#15110f", accent: "#f4b27d", second: "#d4a88c" },
    { id: "abysse-corail", name: "Abysse et corail", base: "#0b141a", accent: "#ff9f87", second: "#67d5e3" },
  ],
  "verre-aurore": [
    { id: "noir-braise", name: "Noir et braise", base: "#0a0a0c", accent: "#ff9a6a", second: "#6edbbf" },
    { id: "noir-monochrome", name: "Noir monochrome", base: "#050506", accent: "#f4f4f6", second: "#9a9aa4" },
    { id: "noir-emeraude", name: "Noir et émeraude", base: "#090c0b", accent: "#5eead4", second: "#a3e6b4" },
    { id: "graphite-glacier", name: "Graphite et glacier", base: "#0d1116", accent: "#7dd3fc", second: "#a5b4fc" },
    { id: "noir-ambre-dore", name: "Noir et ambre doré", base: "#0b0a09", accent: "#f5be6b", second: "#d98a4f" },
    { id: "ardoise-lavande", name: "Ardoise et lavande", base: "#0e0e13", accent: "#b49bff", second: "#f0a6ca" },
    { id: "espresso-cuivre", name: "Espresso et cuivre", base: "#110d0b", accent: "#f29b6e", second: "#d9b48a" },
  ],
  obsidienne: [
    { id: "charbon-perle", name: "Charbon et perle", base: "#141416", accent: "#ecebe8", second: "#f0683a" },
    { id: "papier-encre", name: "Papier et encre", base: "#f6f1e7", accent: "#1b1814", second: "#b8431a" },
    { id: "ardoise-craie", name: "Ardoise et craie", base: "#11161c", accent: "#e8edf2", second: "#6cb6e8" },
    { id: "foret-os", name: "Forêt et os", base: "#0c1411", accent: "#ece6d8", second: "#7fc9a0" },
    { id: "bordeaux-ivoire", name: "Bordeaux et ivoire", base: "#1a0b10", accent: "#f3e9dc", second: "#f0788c" },
    { id: "espresso-sable", name: "Espresso et sable", base: "#16110d", accent: "#eadcc6", second: "#e0954f" },
  ],
};

export const PALETTE_PRESET_NAMES_EN: Record<string, string> = {
  "noir-obsidienne": "Obsidian black",
  "noir-ambre": "Black & amber",
  "graphite-menthe": "Graphite & mint",
  "charbon-rose": "Charcoal & rose",
  "foret-nocturne": "Night forest",
  "espresso-creme": "Espresso & cream",
  "abysse-corail": "Abyss & coral",
  "noir-braise": "Black & ember",
  "noir-monochrome": "Monochrome black",
  "noir-emeraude": "Black & emerald",
  "graphite-glacier": "Graphite & glacier",
  "noir-ambre-dore": "Black & golden amber",
  "ardoise-lavande": "Slate & lavender",
  "espresso-cuivre": "Espresso & copper",
  "charbon-perle": "Charcoal & pearl",
  "papier-encre": "Paper & ink",
  "ardoise-craie": "Slate & chalk",
  "foret-os": "Forest & bone",
  "bordeaux-ivoire": "Burgundy & ivory",
  "espresso-sable": "Espresso & sand",
};

export function palettePresetName(preset: PalettePreset, locale: Locale = "fr"): string {
  return locale === "en" ? (PALETTE_PRESET_NAMES_EN[preset.id] ?? preset.name) : preset.name;
}
