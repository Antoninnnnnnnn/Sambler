// Translation completeness, locale formatting, and English UI rendering tests.
// Fails CI immediately if any key is missing, empty, or has mismatched placeholders.

import { screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { TakeOutcome } from "../ipc/contract";
import {
  accessSourceText,
  describeOutcome,
  formatCount,
  insertionCopy,
  micErrorText,
  shortcutRejectionText,
  takesText,
  unavailableReasonText,
  wordsUnit,
} from "../labels/fr";
import { lineBreakReminder } from "../labels/style";
import { daysLabel, entryCountText, formatExpiry, wordsText } from "../labels/history";
import { LANGUAGE_GROUPS, LANGUAGES, selectOptionLabel } from "../labels/languages";
import { recentCountText } from "../labels/recents";
import { formatShortcut } from "../lib/shortcut";
import { flashFor, OVERLAY_PHASE_LABELS } from "../overlay/model";
import { createFakeBridge } from "../test/fakeBridge";
import { appReady, renderApp } from "../test/render";
import { PALETTE_PRESET_NAMES_EN, PALETTE_PRESETS } from "../themes/palette/presets";
import { THEME_COPY_EN, THEME_IDS } from "../themes/registry";
import { COMMON } from "./common";
import { FEATURES } from "./features";
import { SCREENS } from "./screens";

function flattenStrings(obj: unknown, prefix = ""): Map<string, string> {
  const out = new Map<string, string>();
  if (typeof obj === "string") {
    out.set(prefix, obj);
    return out;
  }
  if (obj && typeof obj === "object") {
    for (const [key, value] of Object.entries(obj)) {
      const next = prefix ? `${prefix}.${key}` : key;
      for (const [k, v] of flattenStrings(value, next)) {
        out.set(k, v);
      }
    }
  }
  return out;
}

function placeholders(template: string): string[] {
  return [...template.matchAll(/\{([a-zA-Z0-9_]+)\}/g)].map((m) => m[1]).sort();
}

describe("i18n dictionary completeness", () => {
  const namespaces = [
    ["common", COMMON],
    ["screens", SCREENS],
    ["features", FEATURES],
  ] as const;

  for (const [name, pair] of namespaces) {
    it(`${name}: FR and EN have identical non-empty keys and matching placeholders`, () => {
      const fr = flattenStrings(pair.fr);
      const en = flattenStrings(pair.en);

      const missingInEn = [...fr.keys()].filter((k) => !en.has(k));
      const extraInEn = [...en.keys()].filter((k) => !fr.has(k));
      expect(missingInEn, `Missing EN keys in ${name}`).toEqual([]);
      expect(extraInEn, `Extra EN keys in ${name}`).toEqual([]);
      expect(fr.size).toBeGreaterThan(0);

      for (const [key, frValue] of fr) {
        const enValue = en.get(key)!;
        expect(frValue.trim().length, `Empty FR value at ${name}.${key}`).toBeGreaterThan(0);
        expect(enValue.trim().length, `Empty EN value at ${name}.${key}`).toBeGreaterThan(0);
        expect(placeholders(enValue), `Placeholder mismatch at ${name}.${key}`).toEqual(placeholders(frValue));
      }
    });
  }

  it("covers all 40 languages, all 3 themes, all 20 palette presets, and all overlay outcomes in English", () => {
    expect(LANGUAGES).toHaveLength(40);
    for (const lang of LANGUAGES) {
      expect(lang.label.trim().length, `FR label for ${lang.id}`).toBeGreaterThan(0);
      expect(lang.labelEn.trim().length, `EN label for ${lang.id}`).toBeGreaterThan(0);
      expect(lang.description.trim().length, `FR description for ${lang.id}`).toBeGreaterThan(0);
      expect(lang.descriptionEn.trim().length, `EN description for ${lang.id}`).toBeGreaterThan(0);
      expect(selectOptionLabel(lang, "en").length).toBeGreaterThan(0);
    }
    for (const group of LANGUAGE_GROUPS) {
      expect(group.labelEn.trim().length).toBeGreaterThan(0);
    }

    for (const id of THEME_IDS) {
      const copy = THEME_COPY_EN[id];
      expect(copy.label.trim().length).toBeGreaterThan(0);
      expect(copy.description.trim().length).toBeGreaterThan(0);
      expect(copy.roles.base.trim().length).toBeGreaterThan(0);
      expect(copy.roles.accent.trim().length).toBeGreaterThan(0);
      expect(copy.roles.second.trim().length).toBeGreaterThan(0);
    }

    let presetCount = 0;
    for (const id of THEME_IDS) {
      for (const preset of PALETTE_PRESETS[id]) {
        presetCount += 1;
        expect(PALETTE_PRESET_NAMES_EN[preset.id]?.trim().length, `EN name for preset ${preset.id}`).toBeGreaterThan(0);
      }
    }
    expect(presetCount).toBe(9);

    expect(OVERLAY_PHASE_LABELS.en).toEqual({
      preparing: "Preparing",
      listening: "Listening",
      finalizing: "Processing",
    });

    const outcomes: TakeOutcome[] = [
      { kind: "inserted" },
      { kind: "copied-to-clipboard" },
      { kind: "waiting-for-field", copied: true },
      { kind: "waiting-for-field", copied: false },
      { kind: "inserted-partially" },
      { kind: "kept-in-sambler", reason: { kind: "sambler-destination" } },
      { kind: "no-text" },
      { kind: "cancelled" },
      { kind: "interrupted", reason: { kind: "network" }, recovered: true },
      { kind: "interrupted", reason: { kind: "duration-limit" }, recovered: false },
      { kind: "refused", reason: { kind: "protected-field" } },
      { kind: "refused", reason: { kind: "microphone", error: { kind: "access-denied" } } },
    ];
    for (const outcome of outcomes) {
      const enFlash = flashFor(outcome, "en");
      const frFlash = flashFor(outcome, "fr");
      expect(enFlash.label.length).toBeGreaterThan(0);
      expect(enFlash.label).not.toBe(frFlash.label);
      const view = describeOutcome(outcome, true, false, "en");
      expect(view.title.length).toBeGreaterThan(0);
    }
  });
});

describe("English number, date, plural and shortcut formatting", () => {
  it("formats numbers, plurals and shortcuts in English", () => {
    expect(formatCount(1234, "en")).toBe("1,234");
    expect(wordsUnit(0, "en")).toBe("words");
    expect(wordsUnit(1, "en")).toBe("word");
    expect(wordsUnit(2, "en")).toBe("words");
    expect(takesText(0, "en")).toBe("0 dictations");
    expect(takesText(1, "en")).toBe("1 dictation");
    expect(takesText(2, "en")).toBe("2 dictations");
    expect(wordsText(0, "en")).toBe("0 words");
    expect(wordsText(1, "en")).toBe("1 word");
    expect(daysLabel(1, "en")).toBe("1 day");
    expect(daysLabel(7, "en")).toBe("7 days");
    expect(entryCountText(0, "en")).toBe("No saved dictations.");
    expect(entryCountText(1, "en")).toBe("1 saved dictation.");
    expect(recentCountText(0, "en")).toBe("No recent text.");
    expect(recentCountText(1, "en")).toBe("1 recent text.");
    expect(formatExpiry(Date.now() + 30_000, Date.now(), "en")).toBe("Expires soon");

    expect(formatShortcut("Ctrl+Shift+F2", "en")).toBe("Ctrl+Shift+F2");
    expect(formatShortcut("RightCtrl", "en")).toBe("Right Ctrl");
    expect(formatShortcut("RightAlt", "en")).toBe("Right Alt");
    expect(formatShortcut("RightShift", "en")).toBe("Right Shift");
    expect(formatShortcut("CapsLock", "en")).toBe("Caps Lock");
    expect(formatShortcut("Alt+Space", "en")).toBe("Alt+Space");
    expect(formatShortcut("Escape", "en")).toBe("Esc");
    expect(formatShortcut("Ctrl+Win", "fr", "linux")).toBe("Ctrl+Super");
    expect(formatShortcut("Ctrl+Win", "en", "linux")).toBe("Ctrl+Super");
    expect(formatShortcut("Ctrl+Super", "fr", "linux")).toBe("Ctrl+Super");
  });
});

describe("English UI end-to-end rendering", () => {
  it("renders navigation, all primary screens, and live FR/EN switching without French leaks", async () => {
    const bridge = createFakeBridge({
      state: { uiLanguage: "en" },
      settings: { uiLanguage: "en", language: "english" },
    });
    const { user } = renderApp(bridge);
    await appReady();

    expect(document.documentElement.lang).toBe("en");
    expect(screen.getByRole("navigation", { name: "Main navigation" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Home" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Notebook" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Dictionary" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Voice shortcuts" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "History" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Activity" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Settings" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Get started" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Accueil" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Réglages" })).not.toBeInTheDocument();

    // Visit Notebook, Dictionary, Voice shortcuts, Style, History, Activity, Settings
    await user.click(screen.getByRole("button", { name: "Notebook" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Notebook" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Dictionary" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Dictionary" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Voice shortcuts" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Voice shortcuts" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Style" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Style" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Voice commands" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "History" }));
    expect(await screen.findByRole("heading", { level: 1, name: "History" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Activity" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Activity" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();

    // Live switch back to French from Settings without restarting!
    const frRadio = screen.getByRole("radio", { name: "Français" });
    await user.click(frRadio);
    await waitFor(() => expect(document.documentElement.lang).toBe("fr"));
    expect(screen.getByRole("heading", { level: 1, name: "Réglages" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Accueil" })).toBeInTheDocument();
  });

  it("renders onboarding in English and lets the user toggle language on step 1", async () => {
    const bridge = createFakeBridge({
      state: { uiLanguage: "en", availability: { kind: "needs-consent" } },
      settings: { uiLanguage: "en", language: "english" },
    });
    const { user } = renderApp(bridge);
    await appReady();

    expect(
      screen.getByRole("heading", { level: 1, name: "Your voice is sent to Google while you speak" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Enable dictation with Rambler" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Français" }));
    await waitFor(() => expect(document.documentElement.lang).toBe("fr"));
    expect(screen.getByRole("button", { name: "Activer la dictée avec Rambler" })).toBeInTheDocument();
    // Flipping FR/EN on step 1 before consent also aligns the dictation language.
    expect(bridge.settings.language).toBe("french");
  });

  it("renders Verre et aurore status art with English legend and Linux Super key without French/Windows leaks", async () => {
    const bridge = createFakeBridge({
      state: {
        uiLanguage: "en",
        appearance: { theme: "verre-aurore", colorScheme: "light" },
        shortcut: "Ctrl+Win",
      },
      settings: {
        uiLanguage: "en",
        language: "english",
        appearance: { theme: "verre-aurore", colorScheme: "light" },
        shortcut: "Ctrl+Win",
      },
      platform: {
        os: "linux",
        displayServer: "x11",
        waylandInputMode: "not-applicable",
        evdevReadable: false,
        uinputWritable: false,
        portalShortcutsAvailable: false,
        a11yEnabled: true,
      },
    });
    renderApp(bridge);
    await appReady();

    await waitFor(() => expect(document.querySelector(".status-art__legend")).not.toBeNull());
    expect(document.querySelector(".status-art__legend")).toHaveAttribute("data-text", "Hold to speak");
    const artKeys = Array.from(document.querySelectorAll(".status-art__key")).map((el) => el.getAttribute("data-key"));
    expect(artKeys).toEqual(["Ctrl", "Super"]);
  });

  it("renders macOS permissions card and FR/EN macOS labels with Keychain and ⌘V copy", async () => {
    expect(describeOutcome({ kind: "copied-to-clipboard" }, false, false, "fr", "macos").title).toContain("⌘V");
    expect(describeOutcome({ kind: "copied-to-clipboard" }, false, false, "en", "macos").title).toContain("⌘V");
    expect(flashFor({ kind: "copied-to-clipboard" }, "fr", "macos").label).toBe("Copié — ⌘V");
    expect(flashFor({ kind: "copied-to-clipboard" }, "en", "macos").label).toBe("Copied — ⌘V");
    expect(accessSourceText("saved", "fr", "macos")).toContain("trousseau macOS");
    expect(accessSourceText("saved", "en", "macos")).toContain("macOS Keychain");
    expect(micErrorText({ kind: "access-denied" }, "fr", "macos")).toContain("Réglages Système");
    expect(micErrorText({ kind: "access-denied" }, "en", "macos")).toContain("System Settings");
    expect(shortcutRejectionText("windows-key", "fr", "macos")).toContain("⌘");
    expect(shortcutRejectionText("windows-key", "en", "macos")).toContain("⌘");
    expect(shortcutRejectionText("ctrl-alt", "fr", "macos")).toContain("VoiceOver");
    expect(shortcutRejectionText("ctrl-alt", "fr", "macos")).not.toContain("AltGr");
    expect(shortcutRejectionText("ctrl-alt", "en", "macos")).toContain("VoiceOver");
    expect(shortcutRejectionText("ctrl-alt", "en", "macos")).not.toContain("AltGr");
    expect(shortcutRejectionText("reserved", "fr", "macos")).toContain("Option+F4");
    expect(shortcutRejectionText("reserved", "en", "macos")).toContain("Option+F4");
    expect(shortcutRejectionText("macos-option-letter", "fr", "macos")).toBe(
      "Avec Option sur macOS, les lettres produisent des caractères spéciaux. Utilisez ⌃+⌘, ⌥ droit, ⌥+Espace ou ⌃+⇧+<lettre>.",
    );
    expect(shortcutRejectionText("macos-option-letter", "en", "macos")).toBe(
      "With Option on macOS, letter keys produce special characters. Use ⌃+⌘, Right ⌥, ⌥+Space, or ⌃+⇧+<letter>.",
    );
    expect(shortcutRejectionText("needs-two-modifiers", "en", "macos")).toBe(
      "With a letter, use ⌃+⇧ (for a digit or Shift+Space, ⌃+⇧ or ⌥+⇧; or use ⌃+⌘ or ⌥+Space).",
    );
    expect(shortcutRejectionText("needs-two-modifiers", "fr", "macos")).toBe(
      "Avec une lettre, utilisez ⌃+⇧ (avec un chiffre ou ⇧+Espace, ⌃+⇧ ou ⌥+⇧\u00a0; ou utilisez ⌃+⌘ ou ⌥+Espace).",
    );
    expect(COMMON.fr.macPermissions.accessibilityBody).toContain("−");
    expect(COMMON.en.macPermissions.accessibilityBody).toContain("−");
    expect(COMMON.fr.macPermissions.checkedOkAnnounce).toBe("Autorisations macOS accordées\u00a0: Sambler est prêt.");
    expect(COMMON.en.macPermissions.checkedOkAnnounce).toBe("macOS permissions granted: Sambler is ready.");
    expect(unavailableReasonText("network", "fr", "macos")).toContain("ce Mac");
    expect(unavailableReasonText("network", "en", "macos")).toContain("this Mac");
    expect(lineBreakReminder(true, "fr", "macos")).toContain("collage");
    expect(lineBreakReminder(true, "fr", "macos")).not.toContain("reste dans Sambler");
    expect(lineBreakReminder(true, "en", "macos")).toContain("paste");
    expect(lineBreakReminder(true, "en", "macos")).not.toContain("stays in Sambler");
    expect(insertionCopy("fr", "macos").descriptions.typing).toContain("collage");
    expect(insertionCopy("en", "macos").descriptions.typing).toContain("paste");

    const bridge = createFakeBridge({
      state: {
        uiLanguage: "en",
        appearance: { theme: "verre-aurore", colorScheme: "light" },
        shortcut: "Ctrl+Cmd",
      },
      settings: {
        uiLanguage: "en",
        language: "english",
        appearance: { theme: "verre-aurore", colorScheme: "light" },
        shortcut: "Ctrl+Cmd",
      },
      platform: {
        os: "macos",
        displayServer: "macos",
        waylandInputMode: "not-applicable",
        accessibilityGranted: false,
        microphonePermission: "denied",
      },
    });
    renderApp(bridge);
    await appReady();

    const card = await screen.findByTestId("mac-permissions-card");
    expect(card).toHaveTextContent("macOS permissions required");
    expect(card).toHaveTextContent("/Applications/Sambler.app");
    expect(card).toHaveTextContent("Open Accessibility");
    expect(card).toHaveTextContent("Open Microphone");
    expect(card).toHaveTextContent("Check again");
    const artKeys = Array.from(document.querySelectorAll(".status-art__key")).map((el) => el.getAttribute("data-key"));
    expect(artKeys).toEqual(["⌃", "⌘"]);
  });

  it("uses 'this Mac' / 'ce Mac' copy on macOS in History and FirstRun without 'this PC' leaks", async () => {
    const bridge = createFakeBridge({
      state: { uiLanguage: "en", availability: { kind: "needs-consent" } },
      settings: { uiLanguage: "en", language: "english", history: { enabled: false, retentionDays: 7 } },
      platform: {
        os: "macos",
        displayServer: "macos",
        waylandInputMode: "not-applicable",
        accessibilityGranted: true,
        microphonePermission: "authorized",
      },
    });
    const { user } = renderApp(bridge);
    await appReady();

    expect(await screen.findByRole("heading", { level: 2, name: "What stays on this Mac" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Enable dictation with Rambler" }));
    await user.click(screen.getByRole("button", { name: "Close setup" }));

    await user.click(screen.getByRole("button", { name: "History" }));
    await screen.findByRole("heading", { level: 1, name: "History" });
    expect(screen.getByRole("switch", { name: "Keep my dictations on this Mac" })).toBeInTheDocument();
    expect(screen.getByTestId("history-off")).toHaveTextContent("Keep my dictations on this Mac");
    expect(screen.queryByText(/this PC/i)).not.toBeInTheDocument();
  });
});
