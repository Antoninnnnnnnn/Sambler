import { afterEach, describe, expect, it } from "vitest";
import { defaultSettings, EVENT_STATE, type UiState } from "../ipc/contract";
import { previewOverlayLocale } from "./overlayPreview";
import {
  createPreviewApps,
  PREVIEW_VOICE_COMMANDS,
  PREVIEW_VOICE_COMMANDS_EN,
  previewVoiceCommands,
} from "./previewApps";
import { findSidebarButton, installPreview, previewLocale, resolvePreviewView } from "./previewBridge";
import { createPreviewCarnet, sampleNotes } from "./previewCarnet";
import { sampleHistory, samplePersonalRules } from "./previewPersonal";
import { sampleActivity } from "./sampleActivity";

const ORIGINAL_SEARCH = window.location.search;

function setSearch(search: string) {
  window.history.replaceState({}, "", `/${search}`);
}

afterEach(() => {
  setSearch(ORIGINAL_SEARCH);
  document.body.innerHTML = "";
});

describe("preview locale query parsing", () => {
  it("defaults to French and enables English only for lang=en", () => {
    expect(previewLocale(new URLSearchParams(""))).toBe("fr");
    expect(previewLocale(new URLSearchParams("lang=fr"))).toBe("fr");
    expect(previewLocale(new URLSearchParams("lang=de"))).toBe("fr");
    expect(previewLocale(new URLSearchParams("lang=en"))).toBe("en");
    expect(previewLocale(new URLSearchParams("scenario=home&lang=EN"))).toBe("en");
    expect(previewOverlayLocale(new URLSearchParams(""))).toBe("fr");
    expect(previewOverlayLocale(new URLSearchParams("lang=en"))).toBe("en");
  });
});

describe("preview ?view= aliases (French and English)", () => {
  it("normalizes case and accents across both languages", () => {
    expect(resolvePreviewView("Accueil")).toBe("home");
    expect(resolvePreviewView("home")).toBe("home");
    expect(resolvePreviewView("Carnet")).toBe("carnet");
    expect(resolvePreviewView("Notebook")).toBe("carnet");
    expect(resolvePreviewView("Dictionnaire")).toBe("dictionary");
    expect(resolvePreviewView("Dictionary")).toBe("dictionary");
    expect(resolvePreviewView("Raccourcis vocaux")).toBe("shortcuts");
    expect(resolvePreviewView("Voice shortcuts")).toBe("shortcuts");
    expect(resolvePreviewView("Shortcuts")).toBe("shortcuts");
    expect(resolvePreviewView("Style")).toBe("style");
    expect(resolvePreviewView("Historique")).toBe("history");
    expect(resolvePreviewView("History")).toBe("history");
    expect(resolvePreviewView("Activité")).toBe("activity");
    expect(resolvePreviewView("Activite")).toBe("activity");
    expect(resolvePreviewView("Activity")).toBe("activity");
    expect(resolvePreviewView("Réglages")).toBe("settings");
    expect(resolvePreviewView("Reglages")).toBe("settings");
    expect(resolvePreviewView("Settings")).toBe("settings");
  });

  it("matches English sidebar buttons from French ?view= aliases and vice versa", () => {
    const enSidebar = document.createElement("aside");
    enSidebar.className = "sidebar";
    for (const title of ["Home", "Notebook", "Dictionary", "Voice shortcuts", "Style", "History", "Activity", "Settings"]) {
      const btn = document.createElement("button");
      btn.title = title;
      enSidebar.appendChild(btn);
    }
    document.body.appendChild(enSidebar);

    expect(findSidebarButton("Carnet")?.title).toBe("Notebook");
    expect(findSidebarButton("Notebook")?.title).toBe("Notebook");
    expect(findSidebarButton("Activité")?.title).toBe("Activity");
    expect(findSidebarButton("Activity")?.title).toBe("Activity");
    expect(findSidebarButton("Shortcuts")?.title).toBe("Voice shortcuts");
    expect(findSidebarButton("Réglages")?.title).toBe("Settings");

    enSidebar.remove();
    const frSidebar = document.createElement("aside");
    frSidebar.className = "sidebar";
    for (const title of ["Accueil", "Carnet", "Dictionnaire", "Raccourcis vocaux", "Style", "Historique", "Activité", "Réglages"]) {
      const btn = document.createElement("button");
      btn.title = title;
      frSidebar.appendChild(btn);
    }
    document.body.appendChild(frSidebar);

    expect(findSidebarButton("Notebook")?.title).toBe("Carnet");
    expect(findSidebarButton("Activity")?.title).toBe("Activité");
    expect(findSidebarButton("Settings")?.title).toBe("Réglages");
  });
});

describe("authentic English sample data", () => {
  it("provides French notes by default and 5 English notes for locale=en", () => {
    expect(sampleNotes().map((n) => n.title)).toEqual([
      "Idées pour la présentation de lundi",
      "Transcription · réunion-equipe.m4a",
      "Courses",
      "Ordre du jour du comité",
      "Lettre à Mme Garnier",
    ]);
    expect(sampleNotes("en").map((n) => n.title)).toEqual([
      "Ideas for Monday’s presentation",
      "Transcription · team-meeting.m4a",
      "Groceries",
      "Committee agenda",
      "Letter to Ms. Parker",
    ]);
    const carnetEn = createPreviewCarnet(() => {}, (_c, m) => { throw new Error(m); }, "en");
    expect(carnetEn.pick_audio_file()).toContain("client-interview.m4a");
  });

  it("localizes personal rules and history for English", () => {
    const rulesEn = samplePersonalRules("en");
    expect(rulesEn.lexicon.map((l) => [l.heard, l.written])).toEqual([
      ["ramble", "Rambler"],
      ["kuber net is", "Kubernetes"],
    ]);
    expect(rulesEn.expressions.map((e) => e.trigger)).toEqual(["my signature", "my email"]);

    const historyEn = sampleHistory(7, "en");
    expect(historyEn.every((entry) => entry.language === "english")).toBe(true);
    expect(historyEn[0].text).toContain("Thursday at 2 pm");
  });

  it("localizes Notepad in sampleActivity and previewApps while keeping FR defaults", () => {
    const today = new Date(2026, 10, 21, 12, 0);
    expect(sampleActivity(today).apps?.some((a) => a.app === "Bloc-notes")).toBe(true);
    const enActivity = sampleActivity(today, "en");
    expect(enActivity.apps?.some((a) => a.app === "Notepad")).toBe(true);
    expect(enActivity.apps?.some((a) => a.app === "Bloc-notes")).toBe(false);

    const appsEn = createPreviewApps(() => "en", () => "english");
    expect(appsEn.get_known_apps().some((a) => a.name === "Notepad")).toBe(true);
    expect(appsEn.get_voice_commands()).toEqual(PREVIEW_VOICE_COMMANDS_EN);
    expect(appsEn.get_voice_commands({ language: "french" })).toEqual(PREVIEW_VOICE_COMMANDS);
    expect(appsEn.get_voice_commands({ language: "auto" })).toEqual(PREVIEW_VOICE_COMMANDS_EN);
  });

  it("renders English voice commands in previewVoiceCommands", () => {
    const settings = { ...defaultSettings(), language: "english" as const };
    const sample =
      "hello Claire, new line the client said open quote it looks great close quote, new paragraph talk soon";
    expect(previewVoiceCommands(sample, settings)).toBe(
      'Hello Claire\nThe client said "it looks great"\n\nTalk soon',
    );
  });
});

describe("installPreview integration", () => {
  it("initializes English mode on ?lang=en and updates uiLanguage live on save_settings", async () => {
    setSearch("?scenario=home&lang=en&panel=0");
    const bridge = installPreview();
    const initialState = await bridge.invoke("get_state");
    const initialSettings = await bridge.invoke("get_settings");
    const mics = await bridge.invoke("list_microphones");
    const drafts = await bridge.invoke("get_recent_drafts");
    const commands = await bridge.invoke("get_voice_commands");

    expect(initialState.uiLanguage).toBe("en");
    expect(initialSettings.uiLanguage).toBe("en");
    expect(initialSettings.language).toBe("english");
    expect(mics.map((m) => m.name)).toEqual(["Microphone Array", "USB Headset"]);
    expect(drafts.length).toBeGreaterThan(0);
    expect(drafts[0].fullText).not.toMatch(/Bonjour|jeudi/i);
    expect(commands).toEqual(PREVIEW_VOICE_COMMANDS_EN);

    const rendered = await bridge.invoke("preview_render", {
      sample: "hello Claire, new line the client said open quote it looks great close quote, new paragraph talk soon",
      settings: initialSettings,
    });
    expect(rendered).toBe('Hello Claire\nThe client said "it looks great"\n\nTalk soon.');

    const emitted: UiState[] = [];
    const unlisten = await bridge.listen(EVENT_STATE, (next) => emitted.push(next));
    await bridge.invoke("save_settings", { settings: { ...initialSettings, uiLanguage: "fr" } });
    expect(emitted[emitted.length - 1]?.uiLanguage).toBe("fr");
    await bridge.invoke("save_settings", { settings: { ...initialSettings, uiLanguage: "system" } });
    expect(emitted[emitted.length - 1]?.uiLanguage).toBe("en");
    unlisten();
  });

  it("preserves French defaults when lang is omitted", async () => {
    setSearch("?scenario=home&panel=0");
    const bridge = installPreview();
    const state = await bridge.invoke("get_state");
    const settings = await bridge.invoke("get_settings");
    const mics = await bridge.invoke("list_microphones");
    const commands = await bridge.invoke("get_voice_commands");

    expect(state.uiLanguage).toBe("fr");
    expect(settings.language).toBe("french");
    expect(mics[0].name).toContain("Réseau de microphones");
    expect(commands).toEqual(PREVIEW_VOICE_COMMANDS);
  });

  it("finishes Hold-to-speak Ctrl+Cmd on Meta or Control keyup in ?platform=macos preview", async () => {
    setSearch("?scenario=home&platform=macos&panel=0");
    const bridge = installPreview();
    const phases: UiState["phase"]["kind"][] = [];
    const unlisten = await bridge.listen(EVENT_STATE, (next) => phases.push(next.phase.kind));

    window.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Meta", code: "MetaLeft", ctrlKey: true, metaKey: true }),
    );
    expect(phases).toContain("listening");

    window.dispatchEvent(new KeyboardEvent("keyup", { key: "Meta", code: "MetaLeft", ctrlKey: true }));
    expect(phases).toContain("finalizing");
    unlisten();
  });
});
