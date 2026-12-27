// Colour arithmetic for the palettes. Pure: hex strings in, hex strings out.

export type Hsl = readonly [hue: number, saturation: number, lightness: number];

const HEX = /^#[0-9a-f]{6}$/;

/** A `#rrggbb` colour in lower case, or null. Accepts a missing `#` and `#rgb`. */
export function parseHex(value: unknown): string | null {
  if (typeof value !== "string") return null;
  let hex = value.trim().toLowerCase();
  if (!hex.startsWith("#")) hex = `#${hex}`;
  if (/^#[0-9a-f]{3}$/.test(hex)) hex = `#${[...hex.slice(1)].map((digit) => digit + digit).join("")}`;
  return HEX.test(hex) ? hex : null;
}

const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

function rgb(hex: string): [number, number, number] {
  const value = parseInt(hex.slice(1), 16);
  return [(value >> 16) & 255, (value >> 8) & 255, value & 255];
}

function toHex(channels: readonly number[]): string {
  return `#${channels.map((channel) => clamp(Math.round(channel), 0, 255).toString(16).padStart(2, "0")).join("")}`;
}

/** `amount` of `over` laid on `under` (also what a translucent `over` looks like there). */
export function mix(under: string, over: string, amount: number): string {
  const a = rgb(under);
  const b = rgb(over);
  return toHex(a.map((channel, index) => channel + (b[index] - channel) * amount));
}

export function alpha(hex: string, opacity: number): string {
  const [r, g, b] = rgb(hex);
  return `rgba(${r}, ${g}, ${b}, ${opacity})`;
}

export function hexToHsl(hex: string): Hsl {
  const [r, g, b] = rgb(hex).map((channel) => channel / 255);
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const lightness = (max + min) / 2;
  const delta = max - min;
  if (delta === 0) return [0, 0, lightness * 100];
  const saturation = delta / (1 - Math.abs(2 * lightness - 1));
  const sector = max === r ? ((g - b) / delta + 6) % 6 : max === g ? (b - r) / delta + 2 : (r - g) / delta + 4;
  return [sector * 60, saturation * 100, lightness * 100];
}

export function hslToHex([hue, saturation, lightness]: Hsl): string {
  const h = ((hue % 360) + 360) % 360;
  const s = clamp(saturation, 0, 100) / 100;
  const l = clamp(lightness, 0, 100) / 100;
  const spread = s * Math.min(l, 1 - l);
  const channel = (n: number) => {
    const k = (n + h / 30) % 12;
    return 255 * (l - spread * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
  };
  return toHex([channel(0), channel(8), channel(4)]);
}

/** WCAG relative luminance, 0 (black) to 1 (white). */
export function luminance(hex: string): number {
  const [r, g, b] = rgb(hex).map((channel) => {
    const value = channel / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG contrast ratio, 1 to 21. */
export function contrast(a: string, b: string): number {
  const [x, y] = [luminance(a), luminance(b)];
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

/** The lowest contrast of a colour over several backgrounds. */
export function worstContrast(color: string, backgrounds: readonly string[]): number {
  return Math.min(...backgrounds.map((background) => contrast(color, background)));
}

/**
 * The colour itself when it reads on every background; otherwise the same hue,
 * lightened (`toward: "light"`) or darkened just enough to reach `ratio`.
 */
export function readable(
  color: string,
  backgrounds: readonly string[],
  ratio: number,
  toward: "light" | "dark",
): string {
  if (worstContrast(color, backgrounds) >= ratio) return color;
  const [hue, saturation, lightness] = hexToHsl(color);
  const step = toward === "light" ? 1 : -1;
  for (let next = lightness + step; next > 0 && next < 100; next += step) {
    const candidate = hslToHex([hue, saturation, next]);
    if (worstContrast(candidate, backgrounds) >= ratio) return candidate;
  }
  return toward === "light" ? "#ffffff" : "#000000";
}

/** The first candidate that reads on `background`, else whichever of black and white does. */
export function inkOn(background: string, candidates: readonly string[] = [], ratio = 4.5): string {
  const found = candidates.find((candidate) => contrast(candidate, background) >= ratio);
  if (found) return found;
  return contrast("#ffffff", background) >= contrast("#000000", background) ? "#ffffff" : "#000000";
}
