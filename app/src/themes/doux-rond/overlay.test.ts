// @vitest-environment node
// The Doux et rond capsule skin, read as text (Vitest serves CSS imports
// empty): custom properties only, so the structure's reduced-motion and
// forced-colours rules always win; a tint for every state the bar shows;
// a capsule and its shadow inside the 360 x 72 window; both schemes.

// @ts-expect-error type error without @types/node package (as in vite.config.ts)
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8").replace(/\r\n/g, "\n");
const skin = read("./overlay.css").replace(/\/\*[\s\S]*?\*\//g, "");
const structure = read("../../overlay/overlay.css");

/** `selector { body }` pairs outside @keyframes. */
function rules(css: string): { selector: string; body: string }[] {
  const withoutKeyframes = css.replace(/@keyframes[^{]+\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, "");
  return [...withoutKeyframes.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((match) => ({
    selector: match[1].trim(),
    body: match[2],
  }));
}

const declarations = (body: string) =>
  body
    .split(";")
    .map((part) => part.trim())
    .filter(Boolean)
    .map((part) => part.slice(0, part.indexOf(":")).trim());

describe("Doux et rond capsule skin", () => {
  const all = rules(skin);

  it("only sets custom properties, under the theme", () => {
    expect(all.length).toBeGreaterThan(5);
    for (const { selector, body } of all) {
      expect(selector).toMatch(/^:root\[data-theme="doux-rond"\]/);
      expect(declarations(body).filter((name) => !name.startsWith("--"))).toEqual([]);
    }
  });

  it("gives every state its colour: pêche listening, lilas processing, menthe, beurre, rose, brume", () => {
    const tinted = (selector: string) => all.find((rule) => rule.selector.includes(selector))?.body ?? "";
    expect(tinted('.bar[data-kind="finalizing"]')).toMatch(/--cap-p1:\s*var\(--cap-lilas-1\)/);
    expect(tinted('.bar[data-meaning="inserted"]')).toMatch(/--cap-p1:\s*var\(--cap-menthe-1\)/);
    expect(tinted('.bar[data-meaning="kept"]')).toMatch(/--cap-p1:\s*var\(--cap-beurre-1\)/);
    expect(tinted('.bar[data-meaning="refused"]')).toMatch(/--cap-p1:\s*var\(--cap-rose-1\)/);
    expect(all.find((rule) => rule.selector.includes('.bar[data-meaning="error"]'))?.body).toMatch(/--cap-rose-1/);
    expect(tinted('.bar[data-meaning="neutral"]')).toMatch(/--cap-p1:\s*var\(--cap-brume-1\)/);
    // Listening is the default tint, set on the bar itself.
    expect(tinted(':root[data-theme="doux-rond"] .bar')).toMatch(/--cap-p1:\s*var\(--cap-voix-1\)/);
  });

  it("redefines its palette for the dark scheme", () => {
    const dark = all.find((rule) => rule.selector === ':root[data-theme="doux-rond"][data-scheme="dark"]');
    expect(dark?.body).toMatch(/--cap-fond:/);
    expect(dark?.body).toMatch(/--cap-encre:/);
  });

  it("fits the fallback bar inside the 420 x 76 overlay window", () => {
    expect(structure).toMatch(/width:\s*420px;/);
    expect(structure).toMatch(/height:\s*76px;/);
    const fallback = structure.slice(structure.indexOf(".bar__fallback"));
    expect(fallback).toMatch(/height:\s*30px;/);
    expect(fallback).toMatch(/margin-bottom:\s*18px;/);
    expect(30 + 18).toBeLessThanOrEqual(76);
  });

  it("swaps the animated canvas to the static accessible fallback in reduced motion and forced colours", () => {
    const reduced = structure.slice(structure.indexOf("@media (prefers-reduced-motion: reduce)"));
    expect(reduced).toMatch(/\.bar__canvas\s*\{\s*display:\s*none;/);
    expect(reduced).toMatch(/\.bar__fallback\s*\{\s*display:\s*inline-flex;/);
    const forced = structure.slice(structure.indexOf("@media (forced-colors: active)"));
    expect(forced).toMatch(/\.bar__canvas\s*\{\s*display:\s*none;/);
    expect(forced).toMatch(/forced-color-adjust:\s*none;/);
  });
});
