// From three colours to a whole theme: every token of `<id>/theme.css` that
// depends on the background, the accent or the second colour. Written inline on
// <html> by appearance.ts, over the theme's own stylesheet; tokens left out
// (status hues, radii, fonts…) keep the stylesheet's value for the scheme.
//
// Two promises, checked in derive.test.ts for every preset and a sweep of
// arbitrary colours: text stays at 4.5:1 or better on every surface, and a
// theme without a glow has no gradient left in its decor.

import type { ThemeId } from "../registry";
import { alpha, contrast, hexToHsl, hslToHex, inkOn, luminance, mix, readable } from "./color";
import { paletteScheme, type ThemePalette } from "./palette";

export type Tokens = Record<`--${string}`, string>;

export interface DerivedTheme {
  scheme: "light" | "dark";
  tokens: Tokens;
  /** Colours as used, once readable. Same order as the manifest's swatches. */
  swatches: readonly [base: string, sheet: string, text: string, accent: string, second: string];
  /** What had to move away from the colour the person picked, to stay readable. */
  adjusted: { base: boolean; accent: boolean; second: boolean };
}

/** Darkest and lightest are fine; a mid grey leaves no room for readable text. */
const DARK_LIMIT = 0.03;
const LIGHT_LIMIT = 0.55;

function usableBase(base: string, dark: boolean): string {
  const [hue, saturation, start] = hexToHsl(base);
  let color = base;
  for (let l = start; dark ? luminance(color) > DARK_LIMIT : luminance(color) < LIGHT_LIMIT; l += dark ? -1 : 1) {
    color = hslToHex([hue, saturation, l]);
  }
  return color;
}

/** Status hues of the themes, moved only if the new background needs it. */
const STATUS = {
  light: { success: "#1d6a4b", warning: "#85510a", error: "#ae2d4d" },
  dark: { success: "#96ebc8", warning: "#ffd98e", error: "#ffb3c6" },
} as const;

const chevron = (color: string) =>
  `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' stroke='%23${color.slice(1)}' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M4 6l4 4 4-4'/%3E%3C/svg%3E")`;

interface Seeds {
  dark: boolean;
  base: string;
  accent: string;
  second: string;
  glow: boolean;
  /** Direction that gains contrast over the background. */
  toward: "light" | "dark";
  /** White on a dark background, a near-black of the background's hue on a light one. */
  pole: string;
}

type Built = Pick<DerivedTheme, "tokens" | "swatches">;

/** The three text ranks, readable on every surface they sit on. */
function textRanks({ base, pole, toward }: Seeds, surfaces: readonly string[], strengths: readonly [number, number]) {
  return {
    "--text-2": readable(mix(base, pole, strengths[0]), surfaces, 4.5, toward),
    "--text-3": readable(mix(base, pole, strengths[1]), surfaces, 4.5, toward),
    "--text-disabled": mix(base, pole, 0.38),
  } satisfies Tokens;
}

/** A solid button of `fill`: its text, then hover and press, always readable. */
function button(fill: string, dark: boolean): Tokens {
  const ink = inkOn(fill, dark || luminance(fill) > 0.3 ? [mix(fill, "#0b0608", 0.88)] : ["#ffffff"]);
  const shade = (amount: number) => {
    const preferred = mix(fill, dark ? "#ffffff" : "#000000", amount);
    return contrast(preferred, ink) >= 4.5 ? preferred : mix(fill, dark ? "#000000" : "#ffffff", amount);
  };
  const safe = (color: string) => (contrast(color, ink) >= 4.5 ? color : fill);
  return {
    "--accent": fill,
    "--accent-hover": safe(shade(0.1)),
    "--accent-pressed": safe(shade(0.18)),
    "--on-accent": ink,
  };
}

function status({ dark, toward }: Seeds, surfaces: readonly string[], sheet: string): Tokens {
  const tokens: Tokens = {};
  for (const [name, hue] of Object.entries(STATUS[dark ? "dark" : "light"])) {
    const soft = mix(sheet, hue, dark ? 0.14 : 0.1);
    tokens[`--${name}`] = readable(hue, [...surfaces, soft], 4.5, toward);
    tokens[`--${name}-soft`] = soft;
  }
  return tokens;
}

/** White thumbs vanish on a very light accent: take the button's ink there. */
const thumbOn = (accent: string, ink: string) => (contrast("#ffffff", accent) >= 1.7 ? "#ffffff" : ink);

/* ---------------------------------------------------------------- Doux et rond */

function douxRond(seeds: Seeds): Built {
  const { dark, base, second, toward, pole } = seeds;
  const white = "#ffffff";
  const black = "#000000";
  const sheet = dark ? mix(base, white, 0.05) : mix(base, white, 0.86);
  const surface = dark ? mix(base, white, 0.085) : mix(base, white, 0.5);
  const surface2 = dark ? mix(base, white, 0.125) : mix(base, black, 0.02);
  const pressed = dark ? mix(base, white, 0.17) : mix(base, black, 0.06);
  const raised = dark ? mix(base, white, 0.11) : sheet;
  const field = dark ? mix(base, white, 0.03) : sheet;
  const border = dark ? mix(base, white, 0.14) : mix(base, black, 0.05);
  const strong = dark ? mix(base, white, 0.21) : mix(base, black, 0.13);

  // The peach of the original is lighter than 3:1 on milk by design: the
  // button is told by its label and its shape.
  const accent = readable(seeds.accent, [sheet], dark ? 3 : 1.8, toward);
  const corail = readable(mix(accent, black, dark ? 0.12 : 0.16), [sheet, surface], 3, toward);
  const soft = mix(sheet, accent, dark ? 0.13 : 0.14);
  const soft2 = mix(sheet, accent, dark ? 0.2 : 0.26);
  const lilas = readable(second, [sheet, surface], 3, toward);
  const veil = mix(sheet, second, dark ? 0.16 : 0.12);
  const heroA = dark ? mix(surface, corail, 0.13) : mix(sheet, accent, 0.28);
  const heroAVivid = dark ? mix(surface, corail, 0.2) : mix(sheet, accent, 0.36);
  const heroB = mix(dark ? surface : sheet, second, dark ? 0.12 : 0.18);

  const surfaces = [base, sheet, surface, surface2, raised, field, soft, veil, heroA, heroAVivid, heroB];
  const text = readable(mix(base, pole, dark ? 0.95 : 0.98), surfaces, 7, toward);
  const ranks = textRanks(seeds, surfaces, dark ? [0.7, 0.6] : [0.78, 0.72]);
  const fill = button(accent, dark);
  const accentInk = readable(corail, [...surfaces, soft2], 4.5, toward);

  const [hue, saturation, lightness] = hexToHsl(accent);
  const voice1 = mix(accent, white, 0.62);
  const voice2 = mix(accent, corail, 0.4);
  const voice3 = hslToHex([hue - 35, saturation * 0.9, Math.min(76, Math.max(56, lightness))]);
  const markMiddle = mix(voice2, second, 0.5);
  const markInk = contrast(white, markMiddle) >= 1.7 ? white : mix(markMiddle, black, 0.85);
  const shadow = dark ? black : pole;

  return {
    swatches: [base, sheet, text, accent, second],
    tokens: {
      "--canvas": base,
      "--sheet": sheet,
      "--surface": surface,
      "--surface-2": surface2,
      "--surface-hover": surface2,
      "--surface-pressed": pressed,
      "--raised": raised,
      "--field-bg": field,
      "--border": border,
      "--border-strong": strong,
      "--input-border": readable(mix(base, pole, 0.36), [field, sheet, surface], 3, toward),
      "--panel-bg": sheet,
      "--panel-bg-solid": sheet,
      "--panel-border": alpha(pole, 0.05),
      "--panel-shadow": dark ? `0 0 0 1px ${alpha(white, 0.03)}` : `0 1px 2px ${alpha(pole, 0.06)}`,
      "--glass-border": border,
      "--glass-shadow": `0 14px 34px -14px ${alpha(shadow, dark ? 0.7 : 0.3)}, 0 0 0 1px ${alpha(pole, 0.05)}`,
      "--glass-strong": dark ? surface : sheet,
      "--text": text,
      ...ranks,
      ...fill,
      "--accent-soft": soft,
      "--accent-soft-2": soft2,
      "--accent-ink": accentInk,
      "--focus": lilas,
      ...status(seeds, surfaces, sheet),
      "--state-listening": accent,
      "--state-listening-soft": soft,
      "--state-working": lilas,
      "--state-working-soft": veil,
      "--voice-high": accent,
      "--wave-from": accent,
      "--wave-to": lilas,
      "--aurora-base": base,
      "--aurora-1": heroA,
      "--aurora-2": heroB,
      "--aurora-3": surface2,
      "--aurora-4": soft,
      "--aurora-live-1": voice2,
      "--aurora-live-2": second,
      "--aurora-live-4": voice3,
      "--key-bg": raised,
      "--key-border": strong,
      "--key-shadow": `0 2px 0 ${strong}`,
      "--switch-thumb": thumbOn(accent, fill["--on-accent"]),
      "--chevron": chevron(ranks["--text-2"]),
      "--mark-tile-from": voice2,
      "--mark-tile-to": second,
      "--mark-ink": markInk,
      "--mark-wave": markInk === white ? voice1 : mix(markMiddle, black, 0.6),
      "--mark-shadow": alpha(shadow, dark ? 0.5 : 0.2),
      "--shadow-xs": `0 1px 2px ${alpha(shadow, dark ? 0.3 : 0.06)}`,
      "--shadow-sm": `0 1px 2px ${alpha(shadow, dark ? 0.3 : 0.06)}, 0 2px 8px -2px ${alpha(shadow, dark ? 0.3 : 0.08)}`,
      "--shadow-md": `0 14px 34px -14px ${alpha(shadow, dark ? 0.7 : 0.3)}, 0 0 0 1px ${alpha(pole, 0.05)}`,
      "--shadow-accent": `inset 0 1px 0 ${alpha(white, 0.25)}, 0 6px 14px -9px ${alpha(shadow, dark ? 0.6 : 0.35)}`,
      "--ring": `0 0 0 4px ${mix(sheet, second, 0.24)}`,
      // From a tint of the accent to its ink, whatever the accent's own depth.
      "--chart-heat-0": pressed,
      "--chart-heat-1": mix(surface, corail, 0.36),
      "--chart-heat-2": mix(surface, corail, 0.62),
      "--chart-heat-3": mix(surface, corail, 0.86),
      "--chart-heat-4": dark ? accent : mix(accentInk, black, 0.25),
      "--chart-bar": mix(surface, corail, 0.7),
      "--chart-bar-strong": corail,
      "--dr-iris-fort": dark ? mix(base, white, 0.07) : mix(base, black, 0.05),
      "--dr-seg-fond": dark ? mix(base, white, 0.015) : surface2,
      "--dr-seg-actif": dark ? pressed : sheet,
      "--dr-corail": corail,
      "--dr-lilas": lilas,
      "--dr-lilas-encre": readable(second, surfaces, 4.5, toward),
      "--dr-lilas-voile": veil,
      "--dr-brume-fond": surface2,
      "--dr-brume-encre": ranks["--text-2"],
      "--dr-hero-a": heroA,
      "--dr-hero-b": heroB,
      "--dr-hero-a-vif": heroAVivid,
      "--dr-hero-trait": alpha(pole, 0.09),
      "--dr-ombre-peche": alpha(shadow, dark ? 0.5 : 0.25),
      "--dr-voix-1": voice1,
      "--dr-voix-2": voice2,
      "--dr-voix-3": voice3,
      "--dr-voix-4": second,
      "--dr-reflet": mix(accent, white, 0.9),
      "--dr-halo": alpha(voice2, 0.45),
      "--dr-lilas-1": mix(second, white, 0.62),
      "--dr-lilas-2": second,
      "--dr-brume-1": dark ? mix(base, white, 0.34) : mix(base, white, 0.2),
      "--dr-brume-2": dark ? mix(base, white, 0.22) : mix(base, black, 0.14),
      "--dr-galet-icone": inkOn(voice2, [mix(voice2, black, 0.86)]),
    },
  };
}

/* ---------------------------------------------------------------- Verre et aurore */

function verreAurore(seeds: Seeds): Built {
  const { dark, base, second, glow, toward, pole } = seeds;
  const white = "#ffffff";
  const black = "#000000";
  // Panels stay dense over the aurora: its colours tint them, never the text.
  const panel = dark ? mix(base, white, 0.055) : mix(base, white, 0.7);
  const rail = dark ? mix(base, white, 0.035) : mix(base, white, 0.5);
  const sheet = dark ? mix(base, white, 0.09) : mix(base, white, 0.9);
  const field = dark ? mix(base, white, 0.03) : mix(base, white, 0.94);
  const wash = (amount: number) => alpha(pole, amount);
  const accent = readable(seeds.accent, [panel, sheet], 3, toward);
  const secondInk = readable(second, [panel, sheet], 3, toward);

  const [h1, s1] = hexToHsl(accent);
  const [h2, s2] = hexToHsl(second);
  const veil = (hue: number, saturation: number) => hslToHex([hue, Math.min(saturation, 72), dark ? 38 : 80]);
  const veils = glow ? [veil(h1, s1), veil(h1 + 18, s1), veil(h2, s2), veil(h1 - 32, s1 * 0.8)] : [];
  const panelAlpha = glow ? (dark ? 0.88 : 0.86) : 1;
  const railAlpha = glow ? (dark ? 0.86 : 0.8) : 1;

  const plate = dark ? mix(panel, white, 0.045) : mix(panel, white, 0.5);
  const hollow = dark ? mix(panel, black, 0.22) : mix(panel, pole, 0.06);
  const raised = dark ? mix(panel, white, 0.08) : mix(panel, white, 0.78);
  const soft = mix(panel, accent, dark ? 0.14 : 0.1);
  const lit = veils.flatMap((color) => [mix(color, panel, panelAlpha), mix(color, rail, railAlpha)]);
  const surfaces = [base, panel, rail, sheet, field, plate, hollow, raised, soft, ...lit];

  const text = readable(mix(base, pole, dark ? 0.95 : 0.98), surfaces, 7, toward);
  const ranks = textRanks(seeds, surfaces, dark ? [0.72, 0.62] : [0.78, 0.72]);
  const fill = button(accent, dark);
  const accentInk = readable(accent, [...surfaces, mix(panel, accent, dark ? 0.22 : 0.17)], 4.5, toward);
  const heat = (amount: number) => mix(panel, accent, amount);
  const shadow = dark ? black : pole;
  // Flat: one colour where the original blends four.
  const live = glow ? [accent, mix(accent, second, 0.35), second, veils[3]] : [accent, accent, accent, accent];
  const tile = dark ? [mix(base, white, 0.16), mix(base, white, 0.07)] : [mix(pole, base, 0.14), pole];
  const tileMiddle = mix(tile[0], tile[1], 0.5);

  return {
    swatches: [base, panel, text, accent, second],
    tokens: {
      "--canvas": base,
      "--sheet": sheet,
      "--surface": dark ? alpha(white, 0.045) : alpha(white, 0.5),
      "--surface-2": dark ? alpha(black, 0.22) : wash(0.06),
      "--surface-hover": dark ? alpha(white, 0.09) : alpha(white, 0.9),
      "--surface-pressed": wash(dark ? 0.13 : 0.1),
      "--raised": dark ? alpha(white, 0.08) : alpha(white, 0.78),
      "--field-bg": field,
      "--border": wash(dark ? 0.1 : 0.11),
      "--border-strong": wash(dark ? 0.18 : 0.2),
      "--input-border": readable(mix(base, pole, 0.36), [field, panel], 3, toward),
      "--titlebar-bg": glow ? alpha(base, 0.3) : "transparent",
      "--rail-bg": alpha(rail, railAlpha),
      "--rail-bg-solid": rail,
      "--panel-bg": alpha(panel, panelAlpha),
      "--panel-bg-solid": panel,
      "--glass-filter": glow ? "blur(var(--glass-blur)) saturate(var(--glass-saturate))" : "none",
      "--glass-border": dark ? alpha(white, 0.09) : alpha(white, 0.62),
      "--glass-edge": dark ? alpha(white, 0.1) : alpha(white, 0.9),
      "--glass-shadow": `0 18px 50px -26px ${alpha(shadow, dark ? 0.55 : 0.22)}`,
      "--glass-strong": sheet,
      "--text": text,
      ...ranks,
      ...fill,
      "--accent-soft": alpha(accent, dark ? 0.14 : 0.1),
      "--accent-soft-2": alpha(accent, dark ? 0.22 : 0.17),
      "--accent-ink": accentInk,
      "--focus": accent,
      ...status(seeds, surfaces, panel),
      "--state-ready": secondInk,
      "--state-ready-soft": alpha(second, 0.15),
      "--state-listening": accent,
      "--state-listening-soft": alpha(accent, 0.14),
      "--voice-low": secondInk,
      "--voice-mid": mix(secondInk, accent, 0.5),
      "--voice-high": accent,
      "--wave-from": text,
      "--wave-to": text,
      "--aurora-base": base,
      "--aurora-1": veils[0] ?? "transparent",
      "--aurora-2": veils[1] ?? "transparent",
      "--aurora-3": veils[2] ?? "transparent",
      "--aurora-4": veils[3] ?? "transparent",
      "--aurora-live-1": live[0],
      "--aurora-live-2": live[1],
      "--aurora-live-3": live[2],
      "--aurora-live-4": live[3],
      "--aurora-strength": glow ? "0.75" : "0",
      "--aurora-curtain-a": glow ? alpha(accent, 0.4) : "transparent",
      "--aurora-curtain-b": glow ? alpha(second, 0.35) : "transparent",
      "--aurora-curtain-strength": glow ? "0.25" : "0",
      "--aurora-grain": glow ? "0.05" : "0",
      "--key-bg": raised,
      "--key-border": wash(0.18),
      "--key-shadow": `0 1.5px 0 ${alpha(shadow, dark ? 0.55 : 0.2)}`,
      "--switch-thumb": thumbOn(accent, fill["--on-accent"]),
      "--chevron": chevron(ranks["--text-2"]),
      "--mark-tile-from": tile[0],
      "--mark-tile-to": tile[1],
      "--mark-ink": inkOn(tileMiddle, [dark ? text : mix(base, white, 0.8)]),
      "--mark-wave": readable(accent, tile, 3, "light"),
      "--mark-shadow": alpha(shadow, dark ? 0.5 : 0.25),
      "--shadow-xs": `inset 0 1px 0 var(--glass-edge), 0 1px 1px ${alpha(shadow, dark ? 0.3 : 0.06)}`,
      "--shadow-sm": `0 1px 3px ${alpha(shadow, dark ? 0.3 : 0.1)}`,
      "--shadow-md": `0 1px 2px ${alpha(shadow, dark ? 0.3 : 0.06)}, 0 10px 26px -14px ${alpha(shadow, dark ? 0.6 : 0.28)}`,
      "--shadow-accent": `inset 0 1px 0 ${alpha(white, 0.2)}, 0 6px 14px -9px ${alpha(shadow, dark ? 0.6 : 0.35)}`,
      "--ring": `0 0 0 3px ${alpha(accent, 0.2)}`,
      "--chart-heat-0": wash(0.07),
      "--chart-heat-1": heat(0.35),
      "--chart-heat-2": heat(0.56),
      "--chart-heat-3": heat(0.78),
      "--chart-heat-4": accent,
      "--chart-bar": heat(0.7),
      "--chart-bar-strong": accent,
      "--chart-grid": wash(0.1),
      "--chart-mark-current": accent,
      "--chart-mark-record": ranks["--text-3"],
      "--va-aurora-display": glow ? "block" : "none",
      "--va-tile": glow ? base : hollow,
      "--va-plate-border": dark ? alpha(white, 0.08) : alpha(white, 0.72),
      "--va-contour": dark ? alpha(black, 0.2) : wash(0.09),
      "--va-shadow": alpha(shadow, dark ? 0.55 : 0.2),
      "--va-shadow-soft": alpha(shadow, dark ? 0.3 : 0.1),
      "--va-key-glass": dark ? mix(base, white, 0.1) : mix(base, white, 0.9),
      "--va-key-drop": alpha(shadow, dark ? 0.55 : 0.2),
      "--va-on-vivid": fill["--on-accent"],
      "--va-window-hover": wash(0.09),
      "--va-segment-on": dark ? alpha(white, 0.13) : alpha(white, 0.94),
    },
  };
}

/* ---------------------------------------------------------------- Obsidienne */

function obsidienne(seeds: Seeds): Built {
  const { dark, base, toward } = seeds;
  const white = "#ffffff";
  const sheet = dark ? mix(base, white, 0.105) : mix(base, white, 0.65);
  const field = dark ? mix(base, white, 0.045) : mix(base, white, 0.65);
  // The accent is the ink: the text and the main action share it.
  const ink = readable(seeds.accent, [base, sheet, field], 9, toward);
  const wash = (amount: number) => alpha(ink, amount);
  const surfaces = [base, sheet, field, ...[base, sheet].flatMap((under) => [mix(under, ink, 0.09), mix(under, ink, 0.15)])];
  const second = readable(seeds.second, [base, sheet], 3, toward);
  const ranks = textRanks({ ...seeds, pole: ink }, surfaces, dark ? [0.74, 0.63] : [0.74, 0.66]);
  const ramp = (amount: number) => mix(base, ink, amount);
  const shadow = alpha(dark ? "#000000" : ink, dark ? 1 : 0.35);

  return {
    swatches: [base, sheet, ink, ink, second],
    tokens: {
      "--canvas": base,
      "--sheet": sheet,
      "--surface": wash(dark ? 0.05 : 0.035),
      "--surface-2": wash(dark ? 0.075 : 0.055),
      "--surface-hover": wash(dark ? 0.09 : 0.06),
      "--surface-pressed": wash(dark ? 0.14 : 0.1),
      "--raised": sheet,
      "--field-bg": field,
      "--border": wash(0.11),
      "--border-strong": wash(0.19),
      "--input-border": readable(ramp(0.4), [field, base], 3, toward),
      "--rail-bg-solid": base,
      "--panel-bg": base,
      "--panel-bg-solid": base,
      "--glass-border": wash(0.12),
      "--glass-shadow": `0 18px 44px -18px ${shadow}`,
      "--glass-strong": sheet,
      "--text": ink,
      ...ranks,
      ...button(ink, dark),
      "--on-accent": base,
      "--accent-hover": ramp(0.88),
      "--accent-pressed": ramp(0.82),
      "--accent-soft": wash(dark ? 0.08 : 0.06),
      "--accent-soft-2": wash(dark ? 0.15 : 0.12),
      "--accent-ink": ink,
      "--focus": ink,
      ...status(seeds, surfaces, base),
      "--success-soft": wash(0.07),
      "--state-listening": second,
      "--state-listening-soft": alpha(second, 0.15),
      "--state-working": ranks["--text-2"],
      "--state-working-soft": wash(0.1),
      "--voice-low": ramp(0.5),
      "--voice-mid": ink,
      "--voice-high": second,
      "--aurora-base": base,
      "--key-bg": sheet,
      "--key-border": wash(0.18),
      "--switch-thumb": base,
      "--switch-thumb-off": dark ? ramp(0.88) : sheet,
      "--chevron": chevron(ranks["--text-2"]),
      "--mark-ink": ink,
      "--mark-wave": ink,
      "--shadow-md": `0 18px 44px -18px ${shadow}`,
      "--ring": `0 0 0 3px ${wash(0.16)}`,
      "--chart-heat-0": ramp(0.07),
      "--chart-heat-1": ramp(0.25),
      "--chart-heat-2": ramp(0.46),
      "--chart-heat-3": ramp(0.7),
      "--chart-heat-4": ink,
      "--chart-bar": ramp(0.46),
      "--chart-bar-strong": ink,
      "--chart-grid": wash(0.11),
      "--chart-mark-current": second,
      "--chart-mark-record": ramp(0.46),
      "--ob-cap-skirt": ramp(0.7),
      "--ob-cap-top": ink,
      "--ob-cap-ink": base,
    },
  };
}

const BUILDERS: Record<ThemeId, (seeds: Seeds) => Built> = {
  "doux-rond": douxRond,
  "verre-aurore": verreAurore,
  obsidienne,
};

export function deriveTheme(theme: ThemeId, palette: ThemePalette): DerivedTheme {
  const scheme = paletteScheme(palette);
  const dark = scheme === "dark";
  const base = usableBase(palette.base, dark);
  const [hue, saturation] = hexToHsl(base);
  const built = BUILDERS[theme]({
    dark,
    base,
    accent: palette.accent,
    second: palette.second,
    glow: palette.glow === true,
    toward: dark ? "light" : "dark",
    pole: dark ? "#ffffff" : hslToHex([hue, Math.min(saturation, 30), 11]),
  });
  return {
    scheme,
    ...built,
    adjusted: {
      base: base !== palette.base,
      accent: built.swatches[3] !== palette.accent,
      second: built.swatches[4] !== palette.second,
    },
  };
}
