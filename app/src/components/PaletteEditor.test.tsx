// The colours of a theme, picked in Réglages > Apparence: ready-made palettes,
// the wheel, the person's own palettes; drawn at once, saved when at rest.

import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppearanceSettings, Settings } from "../ipc/contract";
import { createFakeBridge, type FakeBridge } from "../test/fakeBridge";
import { appReady, axeViolations, renderApp } from "../test/render";
import { APPEARANCE_CACHE_KEY, applyAppearance, DEFAULT_APPEARANCE, readCachedAppearance } from "../themes/appearance";
import { MAX_SAVED_PALETTES } from "../themes/palette/palette";

const root = document.documentElement;
const token = (name: string) => root.style.getPropertyValue(name);
const NOIR = { base: "#0e0e11", accent: "#ffad8e", second: "#a795ff" };

const saves = (bridge: FakeBridge) =>
  bridge.invoke.mock.calls
    .filter(([command]) => command === "save_settings")
    .map(([, args]) => (args as { settings: Settings }).settings.appearance);

async function openAppearance(appearance: AppearanceSettings = { theme: "doux-rond", colorScheme: "light" }) {
  const bridge = createFakeBridge({ settings: { appearance } });
  const { user } = renderApp(bridge);
  await appReady();
  await user.click(screen.getByRole("button", { name: "Réglages" }));
  await screen.findByRole("heading", { level: 1, name: "Réglages" });
  const card = within(screen.getByRole("region", { name: "Apparence" }));
  return { bridge, user, card };
}

const wheel = () => screen.getByRole("slider", { name: /^Teinte et saturation/ });

/** jsdom has no layout: a 200 px disc whose centre is at (100, 100). */
function giveWheelASize() {
  vi.spyOn(wheel(), "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 200, height: 200 } as DOMRect);
}

/** jsdom's pointer events carry no coordinates; mouse events of that type do. */
function pointer(type: "pointerdown" | "pointermove", clientX: number, clientY: number, buttons = 1) {
  fireEvent(wheel(), new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, buttons, clientX, clientY }));
}

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  applyAppearance(DEFAULT_APPEARANCE);
  vi.restoreAllMocks();
});

describe("ready-made palettes", () => {
  it("paint the whole theme, follow the background and come back to the original", async () => {
    const { bridge, user, card } = await openAppearance();
    expect(card.getByRole("radio", { name: "D’origine" })).toBeChecked();
    expect(token("--canvas")).toBe("");

    await user.click(card.getByRole("radio", { name: "Noir obsidienne" }));
    expect(token("--canvas")).toBe(NOIR.base);
    expect(token("--accent")).toBe(NOIR.accent);
    expect(root.dataset.scheme).toBe("dark");
    expect(card.getByRole("group", { name: "Mode" })).toBeDisabled();
    expect(card.getByText(/Suit votre couleur de fond : sombre/)).toBeInTheDocument();
    await waitFor(() => expect(bridge.settings.appearance?.palettes).toEqual({ "doux-rond": NOIR }));

    await user.click(card.getByRole("radio", { name: "D’origine" }));
    expect(token("--canvas")).toBe("");
    expect(token("--accent")).toBe("");
    // The mode chosen before the palette is still there.
    expect(root.dataset.scheme).toBe("light");
    expect(card.getByRole("group", { name: "Mode" })).toBeEnabled();
    await waitFor(() => expect(bridge.settings.appearance).toEqual({ theme: "doux-rond", colorScheme: "light" }));
  });

  it("belong to their theme: each one keeps its own colours", async () => {
    const { bridge, user, card } = await openAppearance();
    await user.click(card.getByRole("radio", { name: "Noir obsidienne" }));
    await user.click(card.getByRole("radio", { name: "Obsidienne" }));
    expect(token("--canvas")).toBe("");
    expect(token("--dr-corail")).toBe("");
    expect(card.queryByRole("radio", { name: "Noir obsidienne" })).toBeNull();
    await user.click(card.getByRole("radio", { name: "Papier et encre" }));
    expect(token("--canvas")).toBe("#f6f1e7");
    expect(root.dataset.scheme).toBe("light");
    await user.click(card.getByRole("radio", { name: "Doux et rond" }));
    expect(token("--canvas")).toBe(NOIR.base);
    await waitFor(() => expect(Object.keys(bridge.settings.appearance?.palettes ?? {})).toHaveLength(2));
  });

  it("are painted from the cache at the next start", async () => {
    const { user, card } = await openAppearance();
    await user.click(card.getByRole("radio", { name: "Noir obsidienne" }));
    await waitFor(() => expect(localStorage.getItem(APPEARANCE_CACHE_KEY)).toContain(NOIR.base));
    cleanup();
    applyAppearance(DEFAULT_APPEARANCE);
    expect(token("--canvas")).toBe("");
    applyAppearance(readCachedAppearance());
    expect(token("--canvas")).toBe(NOIR.base);
  });
});

describe("the wheel", () => {
  it("paints while dragging, and saves once the hand rests", async () => {
    const { bridge, user, card } = await openAppearance();
    await user.click(card.getByRole("radio", { name: "Accent" }));
    giveWheelASize();
    pointer("pointerdown", 200, 100);
    // Right edge: pure red, at the lightness of the peach.
    expect(wheel()).toHaveAttribute("aria-valuetext", "Teinte 0 degrés, saturation 100 %");
    pointer("pointermove", 100, 200);
    await waitFor(() => expect(wheel()).toHaveAttribute("aria-valuetext", "Teinte 90 degrés, saturation 100 %"));
    pointer("pointermove", 0, 100);
    await waitFor(() => expect(wheel()).toHaveAttribute("aria-valuetext", "Teinte 180 degrés, saturation 100 %"));
    const painted = token("--accent");
    expect(painted).toMatch(/^#/);
    expect(saves(bridge)).toHaveLength(0);
    // Without the button held, moving over the disc changes nothing.
    pointer("pointermove", 200, 100, 0);
    expect(token("--accent")).toBe(painted);

    await waitFor(() => expect(saves(bridge)).toHaveLength(1));
    expect(bridge.settings.appearance?.palettes?.["doux-rond"]).toMatchObject({ base: "#f1edf8", second: "#8a76e6" });
    expect(token("--accent")).toBe(painted);
    expect(card.getByRole("radio", { name: "Personnalisées" })).toBeChecked();
  });

  it("works with the keyboard, and keeps the hue through grey", async () => {
    const { user, card } = await openAppearance({ theme: "doux-rond", colorScheme: "light", palettes: { "doux-rond": NOIR } });
    await user.click(card.getByRole("radio", { name: "Accent" }));
    wheel().focus();
    const hue = () => Number(wheel().getAttribute("aria-valuenow"));
    const start = hue();
    await user.keyboard("{ArrowRight}{ArrowRight}");
    expect(hue()).toBe(start + 6);
    for (let i = 0; i < 8; i += 1) await user.keyboard("{Shift>}{ArrowDown}{/Shift}");
    expect(wheel()).toHaveAttribute("aria-valuetext", `Teinte ${start + 6} degrés, saturation 0 %`);
    await user.keyboard("{ArrowUp}");
    expect(hue()).toBe(start + 6);
  });

  it("darkens with the slider down to black, and takes a typed code", async () => {
    const { user, card } = await openAppearance();
    fireEvent.change(card.getByRole("slider", { name: "Luminosité" }), { target: { value: "0" } });
    expect(token("--canvas")).toBe("#000000");
    expect(root.dataset.scheme).toBe("dark");

    const code = card.getByRole("textbox", { name: "Code couleur" });
    expect(code).toHaveValue("#000000");
    await user.clear(code);
    await user.type(code, "0B141A");
    expect(token("--canvas")).toBe("#0b141a");
    await user.clear(code);
    await user.type(code, "#zz");
    expect(token("--canvas")).toBe("#0b141a");
    await user.tab();
    expect(code).toHaveValue("#0b141a");
  });

  it("says when a colour is moved to stay readable", async () => {
    const { card } = await openAppearance();
    expect(card.queryByText(/pour que tout reste lisible/)).toBeNull();
    fireEvent.change(card.getByRole("slider", { name: "Luminosité" }), { target: { value: "55" } });
    expect(card.getByText(/pour que tout reste lisible/)).toBeInTheDocument();
  });

  it("saves a colour still moving before the theme changes", async () => {
    const { bridge, user, card } = await openAppearance();
    fireEvent.change(card.getByRole("slider", { name: "Luminosité" }), { target: { value: "4" } });
    await user.click(card.getByRole("radio", { name: "Obsidienne" }));
    await waitFor(() => expect(bridge.settings.appearance?.theme).toBe("obsidienne"));
    expect(Object.keys(bridge.settings.appearance?.palettes ?? {})).toEqual(["doux-rond"]);
  });

  it("rolls the colours back when the save is refused", async () => {
    const { bridge, user, card } = await openAppearance();
    bridge.handlers.save_settings = () => {
      throw { code: "invalid-settings", message: "Valeur refusée." };
    };
    await user.click(card.getByRole("radio", { name: "Noir obsidienne" }));
    expect(await card.findByText("Ce réglage n’a pas pu être enregistré. Valeur refusée.")).toBeInTheDocument();
    expect(token("--canvas")).toBe("");
    expect(card.getByRole("radio", { name: "D’origine" })).toBeChecked();
  });
});

describe("the person's own palettes", () => {
  it("are named, kept with the settings, and deleted", async () => {
    const { bridge, user, card } = await openAppearance();
    expect(card.queryByRole("textbox", { name: "Garder ces couleurs" })).toBeNull();
    fireEvent.change(card.getByRole("slider", { name: "Luminosité" }), { target: { value: "5" } });
    expect(card.getByRole("button", { name: "Enregistrer" })).toBeDisabled();
    await user.type(card.getByRole("textbox", { name: "Garder ces couleurs" }), "  Ma nuit {Enter}");

    expect(card.getByRole("radio", { name: "Ma nuit" })).toBeChecked();
    expect(card.getByRole("radio", { name: "Ma nuit" })).toHaveFocus();
    expect(card.queryByRole("radio", { name: "Personnalisées" })).toBeNull();
    await waitFor(() => expect(bridge.settings.appearance?.savedPalettes).toHaveLength(1));
    const [saved] = bridge.settings.appearance!.savedPalettes!;
    expect(saved).toMatchObject({ theme: "doux-rond", name: "Ma nuit" });

    // Another palette, then back to it.
    await user.click(card.getByRole("radio", { name: "Noir et ambre" }));
    await user.click(card.getByRole("radio", { name: "Ma nuit" }));
    expect(token("--canvas")).toBe(saved.base);

    // Deleting it keeps the colours on screen, unnamed.
    await user.click(card.getByRole("button", { name: "Supprimer les couleurs « Ma nuit »" }));
    expect(card.queryByRole("radio", { name: "Ma nuit" })).toBeNull();
    expect(card.getByRole("radio", { name: "Personnalisées" })).toBeChecked();
    expect(token("--canvas")).toBe(saved.base);
    await waitFor(() => expect(bridge.settings.appearance?.savedPalettes).toBeUndefined());
  });

  it("stop at the limit, and say so", async () => {
    const savedPalettes = Array.from({ length: MAX_SAVED_PALETTES }, (_, index) => ({
      id: `p${index}`,
      theme: "obsidienne",
      name: `Jeu ${index}`,
      ...NOIR,
    }));
    const { card } = await openAppearance({ theme: "doux-rond", colorScheme: "light", savedPalettes });
    fireEvent.change(card.getByRole("slider", { name: "Luminosité" }), { target: { value: "5" } });
    expect(card.queryByRole("textbox", { name: "Garder ces couleurs" })).toBeNull();
    expect(card.getByText(/24 jeux de couleurs/)).toBeInTheDocument();
  });
});

describe("Verre et aurore", () => {
  it("keeps or drops its aurora", async () => {
    const { bridge, user, card } = await openAppearance({ theme: "verre-aurore", colorScheme: "dark" });
    const aurora = () => card.getByRole("switch", { name: "Aurore derrière la fenêtre" });
    expect(aurora()).toBeChecked();
    await user.click(aurora());
    expect(token("--va-aurora-display")).toBe("none");
    expect(token("--canvas")).toBe("#100a10");
    await waitFor(() => expect(bridge.settings.appearance?.palettes?.["verre-aurore"]).toBeDefined());
    // Back on, with the original colours: the original theme again.
    await user.click(aurora());
    expect(token("--va-aurora-display")).toBe("");
    expect(card.getByRole("radio", { name: "D’origine" })).toBeChecked();
    await user.click(card.getByRole("radio", { name: "Doux et rond" }));
    expect(card.queryByRole("switch", { name: "Aurore derrière la fenêtre" })).toBeNull();
  });
});

it("has no detectable accessibility violations, with a palette of one's own", async () => {
  const { card } = await openAppearance({
    theme: "doux-rond",
    colorScheme: "light",
    palettes: { "doux-rond": { ...NOIR, base: "#101010" } },
    savedPalettes: [{ id: "a", theme: "doux-rond", name: "Nuit", ...NOIR }],
  });
  expect(card.getByRole("button", { name: "Supprimer les couleurs « Nuit »" })).toBeInTheDocument();
  expect(await axeViolations(screen.getByRole("region", { name: "Apparence" }))).toEqual([]);
});
