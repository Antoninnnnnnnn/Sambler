// @vitest-environment node
// Any three colours must give a usable theme. Checked on every ready-made
// palette and on a sweep of arbitrary ones, extremes included.

// @ts-expect-error type error without @types/node package (as in vite.config.ts)
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { THEME_IDS, THEMES, type ThemeId } from "../registry";
import { contrast, hexToHsl, hslToHex, mix, parseHex } from "./color";
import { deriveTheme } from "./derive";
import { originalPalette, paletteScheme, type ThemePalette } from "./palette";
import { PALETTE_PRESETS } from "./presets";

const read = (path: string): string =>
  readFileSync(new URL(path, import.meta.url), "utf8").replace(/\r\n/g, "\n").replace(/\/\*[\s\S]*?\*\//g, "");

const BASES = ["#000000", "#ffffff", "#808080", "#0a0a0c", "#ff0000", "#0000ff", "#ffff00", "#00ff00", "#7a5230", "#f6f1e7", "#5b2a86", "#c0c0c0"];
const INKS = ["#000000", "#ffffff", "#808080", "#ff9a6a", "#0000ff", "#ffff00", "#00ff88", "#331111"];

const sweep: ThemePalette[] = BASES.flatMap((base) =>
  INKS.flatMap((accent, index) => {
    const second = INKS[(index + 3) % INKS.length];
    return [
      { base, accent, second },
      { base, accent, second, glow: true },
    ];
  }),
);

/** A token as an opaque colour, `rgba()` laid on `under`. */
function solid(value: string, under: string): string {
  const match = value.match(/^rgba\((\d+), (\d+), (\d+), ([\d.]+)\)$/);
  if (!match) return value;
  const hex = `#${match.slice(1, 4).map((channel) => Number(channel).toString(16).padStart(2, "0")).join("")}`;
  return mix(under, hex, Number(match[4]));
}

/** Pairs of the worst cases found below their ratio, or nothing. */
function failures(theme: ThemeId, palette: ThemePalette): string[] {
  const { tokens } = deriveTheme(theme, palette);
  const at = (name: string, under = "#000000") => solid(tokens[name as `--${string}`], under);
  const panel = at("--panel-bg-solid");
  const on = (name: string) => at(name, panel);
  const grounds = {
    canvas: at("--canvas"),
    panel,
    sheet: on("--sheet"),
    surface: on("--surface"),
    "surface-2": on("--surface-2"),
    raised: on("--raised"),
    field: on("--field-bg"),
    soft: on("--accent-soft"),
    ...(theme === "doux-rond" ? { heroA: on("--dr-hero-a"), heroB: on("--dr-hero-b"), veil: on("--dr-lilas-voile") } : {}),
    ...(palette.glow && theme === "verre-aurore"
      ? Object.fromEntries(
          [1, 2, 3, 4].flatMap((n) => [
            [`panel over aurora ${n}`, at("--panel-bg", at(`--aurora-${n}`))],
            [`rail over aurora ${n}`, at("--rail-bg", at(`--aurora-${n}`))],
          ]),
        )
      : {}),
  };
  const found: string[] = [];
  const check = (ink: string, ground: string, background: string, ratio: number) => {
    const actual = contrast(at(ink), background);
    // Rounding to 8-bit channels costs a few hundredths.
    if (actual < ratio - 0.05) found.push(`${ink} on ${ground}: ${actual.toFixed(2)}`);
  };
  for (const [name, background] of Object.entries(grounds)) {
    check("--text", name, background, 6);
    for (const ink of ["--text-2", "--text-3", "--accent-ink", "--success", "--error", "--warning"]) check(ink, name, background, 4.5);
  }
  for (const fill of ["--accent", "--accent-hover", "--accent-pressed"]) check("--on-accent", fill, at(fill), 4.5);
  for (const tone of ["success", "warning", "error"]) check(`--${tone}`, `${tone}-soft`, on(`--${tone}-soft`), 4.5);
  check("--input-border", "field", grounds.field, 3);
  check("--focus", "panel", panel, 3);
  check("--switch-thumb", "accent", at("--accent"), 1.65);
  return found;
}

describe("a derived theme stays readable", () => {
  it.each(THEME_IDS)("%s, on its ready-made palettes", (theme) => {
    for (const preset of PALETTE_PRESETS[theme]) {
      expect(failures(theme, preset), preset.name).toEqual([]);
      const { adjusted } = deriveTheme(theme, preset);
      expect(adjusted, preset.name).toEqual({ base: false, accent: false, second: false });
    }
    for (const scheme of ["light", "dark"] as const) expect(failures(theme, originalPalette(theme, scheme))).toEqual([]);
  });

  it.each(THEME_IDS)("%s, on arbitrary colours", (theme) => {
    for (const palette of sweep) expect(failures(theme, palette), JSON.stringify(palette)).toEqual([]);
  });

  it("follows the background: dark or light, and says when it had to move a colour", () => {
    expect(deriveTheme("doux-rond", { base: "#0e0e11", accent: "#ffad8e", second: "#a795ff" }).scheme).toBe("dark");
    expect(deriveTheme("doux-rond", { base: "#f6f1e7", accent: "#ffad8e", second: "#a795ff" }).scheme).toBe("light");
    const grey = deriveTheme("obsidienne", { base: "#808080", accent: "#808080", second: "#808080" });
    expect(grey.adjusted).toEqual({ base: true, accent: true, second: true });
    expect(grey.tokens["--canvas"]).not.toBe("#808080");
  });

  it.each(THEME_IDS)("%s native theme.css meets WCAG 1.4.11 (>= 3:1) for --input-border in light and dark", (theme) => {
    const css = read(`../${theme}/theme.css`);
    const extractBlock = (selector: string) => {
      const start = css.indexOf(`${selector} {`);
      const body = css.slice(start, css.indexOf("\n}", start));
      return new Map([...body.matchAll(/^\s*(--[a-z0-9-]+)\s*:\s*([^;]+);/gm)].map((m) => [m[1], m[2].trim()]));
    };
    const light = extractBlock(`:root[data-theme="${theme}"]`);
    const dark = new Map([...light, ...extractBlock(`:root[data-theme="${theme}"][data-scheme="dark"]`)]);
    for (const [schemeName, map] of [
      ["light", light],
      ["dark", dark],
    ] as const) {
      const fieldBg = map.get("--field-bg")!;
      const panelBg = map.get("--panel-bg-solid")!;
      const inputBorderRaw = map.get("--input-border")!;
      const onField = solid(inputBorderRaw, fieldBg);
      const onPanel = solid(inputBorderRaw, panelBg);
      expect(contrast(onField, fieldBg), `${theme} ${schemeName} --input-border vs --field-bg`).toBeGreaterThanOrEqual(3);
      expect(contrast(onPanel, panelBg), `${theme} ${schemeName} --input-border vs --panel-bg-solid`).toBeGreaterThanOrEqual(3);
    }
  });
});

describe("a derived theme covers its stylesheet", () => {
  const block = (css: string, selector: string) => {
    const start = css.indexOf(`${selector} {`);
    return css.slice(start, css.indexOf("\n}", start));
  };
  const declared = (css: string) => new Map([...css.matchAll(/^\s*(--[a-z0-9-]+)\s*:\s*([^;]+);/gm)].map((m) => [m[1], m[2]]));

  /** Kept from the stylesheet on purpose: status hues that mean something, and the system's own red. */
  const KEPT =
    /^--(titlebar-close-|on-titlebar-close|danger|on-danger|switch-thumb-(off|shadow)|state-(ready|working)|voice-(low|mid)|aurora-(live-3|curtain|blend|\d|live)|rail-|titlebar-|panel-(border|shadow)|glass-(edge|blur)|mark-(tile|shadow)|key-shadow|shadow-|dr-(sur-menthe|menthe|beurre|rose))/;

  it.each(THEME_IDS)("%s", (theme) => {
    const css = read(`../${theme}/theme.css`);
    const tokens = declared(block(css, `:root[data-theme="${theme}"]`));
    const derived = deriveTheme(theme, originalPalette(theme, "dark")).tokens;
    // Nothing invented: each derived token exists in the theme (or its charts).
    const unknown = Object.keys(derived).filter((name) => !tokens.has(name) && !name.startsWith("--chart-"));
    expect(unknown).toEqual([]);
    // Nothing forgotten: every token holding a colour is derived or kept knowingly.
    const colour = /#[0-9a-f]{3,8}\b|rgba?\(/i;
    const missed = [...tokens].filter(([name, value]) => colour.test(value) && !(name in derived) && !KEPT.test(name));
    expect(missed.map(([name]) => name)).toEqual([]);
  });

  it("Verre et aurore without its aurora has no gradient, blur or moving light", () => {
    const { tokens } = deriveTheme("verre-aurore", PALETTE_PRESETS["verre-aurore"][0]);
    expect(tokens["--va-aurora-display"]).toBe("none");
    expect(tokens["--glass-filter"]).toBe("none");
    expect(Object.values(tokens).join(" ")).not.toMatch(/gradient/);
    // The places that blend the four live colours show a single one.
    expect(new Set([1, 2, 3, 4].map((n) => tokens[`--aurora-live-${n}` as `--${string}`])).size).toBe(1);
  });
});

describe("palettes", () => {
  it("have distinct ids, names and colours, and valid ones", () => {
    for (const theme of THEME_IDS) {
      const presets = PALETTE_PRESETS[theme];
      expect(new Set(presets.map((p) => p.id)).size).toBe(presets.length);
      expect(new Set(presets.map((p) => p.name)).size).toBe(presets.length);
      for (const { base, accent, second } of presets) for (const c of [base, accent, second]) expect(parseHex(c)).toBe(c);
    }
  });

  it("start from the theme's own colours", () => {
    expect(originalPalette("doux-rond", "dark")).toEqual({ base: "#1a1631", accent: "#ffad8e", second: "#a795ff" });
    expect(originalPalette("verre-aurore", "light").glow).toBe(true);
    for (const theme of THEME_IDS) {
      for (const scheme of ["light", "dark"] as const) {
        expect(paletteScheme(originalPalette(theme, scheme)), `${THEMES[theme].label} ${scheme}`).toBe(scheme);
      }
    }
  });

  it("convert between hex and HSL without drifting", () => {
    for (const hex of [...BASES, ...INKS]) expect(hslToHex(hexToHsl(hex))).toBe(hex);
    expect(parseHex("ABC")).toBe("#aabbcc");
    expect(parseHex(" #0A0a0C ")).toBe("#0a0a0c");
    for (const bad of ["", "#12345", "red", "#gggggg", null, 12]) expect(parseHex(bad)).toBeNull();
  });
});
