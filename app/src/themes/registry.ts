// Visual themes. A theme is data (this manifest) plus CSS keyed on
// `:root[data-theme="<id>"]` and `[data-scheme="dark"]`, and optionally a few
// theme-owned pieces (a backdrop, an overlay skin). Pure data: no React, no
// DOM, so the floating bar can import it too. See README.md in this folder.
//
// An id that is no longer here (« sable », removed in milestone 5) may still
// sit in the native settings or the cache: `isThemeId` rejects it and the
// appearance falls back to DEFAULT_THEME.

/** In the order they are offered, the default first. */
import type { Locale } from "../i18n/locale";

export const THEME_IDS = ["doux-rond", "verre-aurore", "obsidienne"] as const;
export type ThemeId = (typeof THEME_IDS)[number];

export const DEFAULT_THEME: ThemeId = "doux-rond";

export interface ThemeManifest {
  id: ThemeId;
  /** Name shown in Réglages > Apparence. */
  label: string;
  /** One short sentence under the name. */
  description: string;
  /**
   * 3 to 5 colours for the picker preview, per scheme. By position:
   * background, surface (sheet), text, accent, then an optional second accent.
   */
  swatches: { light: readonly string[]; dark: readonly string[] };
  /** Optional ambient colours drawn behind the preview (e.g. the aurora). */
  glow?: { light: readonly string[]; dark: readonly string[] };
  /** What each colour of a palette paints, as named in the colour picker. */
  roles: { base: string; accent: string; second: string };
  /** The theme has a decor of light that a palette may keep or drop. */
  canGlow?: boolean;
}

export const THEMES: Record<ThemeId, ThemeManifest> = {
  "verre-aurore": {
    id: "verre-aurore",
    label: "Verre et aurore",
    description: "Du verre dépoli sur une aube lente, qui s’éclaire quand vous parlez.",
    swatches: {
      light: ["#f4ece6", "#fffaf6", "#2a1c21", "#b4461a", "#3cc4a2"],
      dark: ["#100a10", "#241820", "#f7ede7", "#ff9a6a", "#6edbbf"],
    },
    glow: {
      light: ["#ffb08a", "#ffd27a", "#a6e2cf", "#f6b0c2"],
      dark: ["#c4471e", "#d48a26", "#138470", "#93294f"],
    },
    roles: { base: "Fond", accent: "Accent", second: "Secondaire" },
    canGlow: true,
  },
  "doux-rond": {
    id: "doux-rond",
    label: "Doux et rond",
    description: "Des galets pêche et lilas qui respirent avec votre voix, sur une feuille de lait.",
    // Iris (window), lait (sheet), encre, pêche (voice and action), lilas.
    swatches: {
      light: ["#f1edf8", "#ffffff", "#2a2342", "#ffa584", "#8a76e6"],
      dark: ["#1a1631", "#231d3e", "#f5f1ff", "#ffad8e", "#a795ff"],
    },
    // The soft desktop the pebble window rests on, in the preview only.
    glow: {
      light: ["#cfede2", "#dcd0fa", "#dcd0fa", "#ffdccb"],
      dark: ["#0f3a3c", "#22205a", "#22205a", "#3a1f45"],
    },
    roles: { base: "Fond", accent: "Accent", second: "Secondaire" },
  },
  obsidienne: {
    id: "obsidienne",
    label: "Obsidienne",
    description: "Du noir, du blanc et rien de trop : le texte d’abord.",
    // Fond, élément posé, encre, action (l'encre elle-même), voix.
    swatches: {
      light: ["#ffffff", "#f0f0f1", "#0b0b0c", "#0b0b0c", "#f0683a"],
      dark: ["#000000", "#1b1b1e", "#f5f3f0", "#f5f3f0", "#f0683a"],
    },
    roles: { base: "Fond", accent: "Encre", second: "Voix" },
  },
};

export function isThemeId(value: unknown): value is ThemeId {
  return typeof value === "string" && (THEME_IDS as readonly string[]).includes(value);
}

export interface ThemeCopy {
  label: string;
  description: string;
  roles: { base: string; accent: string; second: string };
}

export const THEME_COPY_EN: Record<ThemeId, ThemeCopy> = {
  "verre-aurore": {
    label: "Aurora glass",
    description: "Frosted glass over a gentle aurora that brightens as you speak.",
    roles: { base: "Background", accent: "Accent", second: "Secondary" },
  },
  "doux-rond": {
    label: "Soft & round",
    description: "Warm peach and lilac pebbles breathing with your voice on a pale sheet.",
    roles: { base: "Background", accent: "Accent", second: "Secondary" },
  },
  obsidienne: {
    label: "Obsidian",
    description: "Black, white, and nothing extra: your text comes first.",
    roles: { base: "Background", accent: "Ink", second: "Voice" },
  },
};

export function themeCopy(id: ThemeId, locale: Locale = "fr"): ThemeCopy {
  if (locale === "en") return THEME_COPY_EN[id];
  const manifest = THEMES[id];
  return { label: manifest.label, description: manifest.description, roles: manifest.roles };
}
