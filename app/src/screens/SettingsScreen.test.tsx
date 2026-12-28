import { act, createEvent, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { PlatformInfo, Settings, UiState } from "../ipc/contract";
import { createFakeBridge } from "../test/fakeBridge";
import { appReady, axeViolations, liveRegion, renderApp } from "../test/render";

async function openSettings(
  options: { state?: Partial<UiState>; settings?: Partial<Settings>; platform?: Partial<PlatformInfo> } = {},
) {
  const bridge = createFakeBridge(options);
  const view = renderApp(bridge);
  await appReady();
  await view.user.click(screen.getByRole("button", { name: "Réglages" }));
  await screen.findByRole("heading", { level: 1, name: "Réglages" });
  return { bridge, ...view };
}

const savedSettings = (bridge: ReturnType<typeof createFakeBridge>) =>
  bridge.invoke.mock.calls
    .filter(([command]) => command === "save_settings")
    .map(([, args]) => (args as { settings: Settings }).settings);

const lastSaved = (bridge: ReturnType<typeof createFakeBridge>) => {
  const saved = savedSettings(bridge);
  return saved[saved.length - 1];
};

describe("Réglages", () => {
  it("says that changes apply to the next dictation", async () => {
    await openSettings();
    expect(screen.getByText(/s’applique à la prochaine dictée/)).toBeInTheDocument();
  });

  it("lists its sections and moves the focus to the one chosen", async () => {
    const { user } = await openSettings();
    const toc = screen.getByRole("navigation", { name: "Sections des réglages" });
    for (const name of [
      "Micro",
      "Raccourci",
      "Langue",
      "Insertion",
      "Destination",
      "Barre de dictée",
      "Récents",
      "Démarrage",
      "Accès à Rambler",
      "Confidentialité",
    ]) {
      expect(within(toc).getByRole("link", { name })).toBeInTheDocument();
    }
    await user.click(within(toc).getByRole("link", { name: "Insertion" }));
    expect(screen.getByRole("region", { name: "Insertion" })).toHaveFocus();
    expect(within(toc).getByRole("link", { name: "Insertion" })).toHaveAttribute("aria-current", "true");
    expect(within(toc).getByRole("link", { name: "Apparence" })).not.toHaveAttribute("aria-current");
  });

  it("marks the section being read while the sheet scrolls", async () => {
    const observers: { callback: IntersectionObserverCallback; targets: Element[] }[] = [];
    class FakeObserver {
      targets: Element[] = [];
      constructor(callback: IntersectionObserverCallback) {
        observers.push({ callback, targets: this.targets });
      }
      observe(target: Element) {
        this.targets.push(target);
      }
      disconnect() {}
    }
    vi.stubGlobal("IntersectionObserver", FakeObserver);
    try {
      await openSettings();
      const toc = screen.getByRole("navigation", { name: "Sections des réglages" });
      expect(within(toc).getByRole("link", { name: "Apparence" })).toHaveAttribute("aria-current", "true");
      const { callback, targets } = observers[observers.length - 1];
      expect(targets.map((target) => target.id)).toContain("settings-recents");
      const entry = (id: string, isIntersecting: boolean) =>
        ({ target: document.getElementById(id)!, isIntersecting }) as unknown as IntersectionObserverEntry;
      act(() =>
        callback([entry("settings-appearance", false), entry("settings-recents", true)], {} as IntersectionObserver),
      );
      expect(within(toc).getByRole("link", { name: "Récents" })).toHaveAttribute("aria-current", "true");
      act(() => callback([entry("settings-indicator", true)], {} as IntersectionObserver));
      // The first section of the band, in reading order.
      expect(within(toc).getByRole("link", { name: "Barre de dictée" })).toHaveAttribute("aria-current", "true");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("lists all Rambler languages with quick-pick chips, French by default", async () => {
    const { bridge, user } = await openSettings();
    const select = screen.getByRole("combobox", { name: "Langue de dictée" });
    expect(select).toHaveValue("french");
    expect(select).toHaveAccessibleDescription(/Reconnaissance et typographie françaises\./);
    expect(within(select).getAllByRole("option").length).toBe(40);
    expect(within(select).getByRole("option", { name: /Espagnol — Español/ })).toBeInTheDocument();
    expect(within(select).getByRole("option", { name: /Japonais — 日本語/ })).toBeInTheDocument();
    expect(within(select).getByRole("option", { name: /Hindi — हिन्दी/ })).toBeInTheDocument();
    expect(within(select).getByRole("option", { name: /Tamoul — தமிழ்/ })).toBeInTheDocument();

    const chips = screen.getByRole("group", { name: "Langues fréquentes" });
    expect(within(chips).getByRole("button", { name: "Français" })).toHaveAttribute("aria-pressed", "true");

    await user.selectOptions(select, "japanese");
    await waitFor(() => expect(lastSaved(bridge)?.language).toBe("japanese"));
    expect(select).toHaveAccessibleDescription(/Langue officiellement optimisée par Rambler \(ja-JP\)\./);
  });

  it("keeps an explicit language from older settings", async () => {
    await openSettings({ settings: { language: "auto" } });
    expect(screen.getByRole("combobox", { name: "Langue de dictée" })).toHaveValue("auto");
    expect(screen.getByRole("button", { name: "Auto (FR / EN)" })).toHaveAttribute("aria-pressed", "true");
  });

  it("says what Google receives and what stays on this PC", async () => {
    await openSettings();
    const privacy = screen.getByRole("region", { name: "Confidentialité" });
    expect(within(privacy).getByRole("heading", { level: 3, name: "Ce que reçoit Google" })).toBeInTheDocument();
    expect(privacy).toHaveTextContent(
      /Votre voix pendant la dictée, la langue, les données d’accès de la session, ainsi que les mots de votre dictionnaire et vos consignes Rambler si vous en configurez\./,
    );
    expect(within(privacy).getByRole("heading", { level: 3, name: "Ce qui reste sur ce PC" })).toBeInTheDocument();
    expect(privacy).toHaveTextContent(/Le texte de vos documents, le titre des fenêtres, le presse-papiers/);
  });

  it("saves each change with save_settings", async () => {
    const { bridge, user } = await openSettings();
    await user.selectOptions(screen.getByRole("combobox", { name: "Langue de dictée" }), "english");
    await user.click(screen.getByRole("switch", { name: "Toujours garder le texte dans Sambler" }));
    await user.click(screen.getByRole("radio", { name: "5 minutes" }));
    await user.click(screen.getByRole("radio", { name: /Bascule/ }));
    await waitFor(() => expect(savedSettings(bridge)).toHaveLength(4));
    expect(lastSaved(bridge)).toMatchObject({
      language: "english",
      alwaysKeepInSambler: true,
      draftMinutes: 5,
      gesture: "toggle",
    });
  });

  it("chooses how text is inserted, instant paste by default", async () => {
    const { bridge, user } = await openSettings();
    const paste = screen.getByRole("radio", { name: "Instantanée (collage, presse-papiers restauré)" });
    const typing = screen.getByRole("radio", { name: "Frappe caractère par caractère" });
    expect(paste).toBeChecked();
    expect(paste).toHaveAccessibleDescription(/votre presse-papiers précédent est remis en place/);
    expect(typing).toHaveAccessibleDescription(/sans jamais toucher au presse-papiers\. Une seule ligne à la fois\./);
    await user.click(typing);
    await waitFor(() => expect(lastSaved(bridge)).toMatchObject({ insertion: "typing" }));
    expect(typing).toBeChecked();
  });

  it("chooses where the text goes, the field of departure by default", async () => {
    const { bridge, user } = await openSettings();
    const group = screen.getByRole("group", { name: "Où insérer le texte" });
    expect(group).toHaveAccessibleDescription("Un champ de mot de passe ne reçoit jamais de texte.");
    const original = within(group).getByRole("radio", { name: "Dans le champ de départ" });
    const cursor = within(group).getByRole("radio", { name: "Là où se trouve le curseur à la fin" });
    expect(original).toBeChecked();
    expect(original).toHaveAccessibleDescription(
      /Même si vous changez de fenêtre pendant la dictée, du moment que vous y revenez\s; sinon le texte reste dans Sambler\./,
    );
    await user.click(cursor);
    await waitFor(() => expect(lastSaved(bridge)).toMatchObject({ insertionTarget: "cursor-at-end" }));

    // Without effect while the text always stays in Sambler.
    await user.click(screen.getByRole("switch", { name: "Toujours garder le texte dans Sambler" }));
    await waitFor(() => expect(cursor).toBeDisabled());
    expect(group).toHaveAccessibleDescription(/^Sans effet tant que le texte est toujours gardé dans Sambler\./);
  });

  it("rolls back a refused change and shows the error", async () => {
    const { bridge, user } = await openSettings();
    bridge.handlers.save_settings = () => {
      throw { code: "invalid", message: "Valeur refusée." };
    };
    const sound = screen.getByRole("switch", { name: "Son de début et de fin" });
    await user.click(sound);
    expect(await screen.findByText("Ce réglage n’a pas pu être enregistré. Valeur refusée.")).toBeInTheDocument();
    expect(sound).not.toBeChecked();
  });

  it("moves the dictation bar", async () => {
    const { bridge, user } = await openSettings();
    await user.selectOptions(screen.getByRole("combobox", { name: "Position de la barre" }), "top-center");
    await waitFor(() => expect(lastSaved(bridge)?.indicator.position).toBe("top-center"));
  });

  it("captures a new shortcut in accelerator syntax", async () => {
    const { bridge, user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    expect(capture).toHaveFocus();
    fireEvent.keyDown(capture, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyDown(capture, { key: "Shift", code: "ShiftLeft", ctrlKey: true, shiftKey: true });
    expect(capture).toHaveTextContent("Ctrl+Maj+…");
    fireEvent.keyDown(capture, { key: "D", code: "KeyD", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("Ctrl+Shift+D"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Ctrl+Maj+D");
    expect(screen.getByRole("button", { name: "Modifier le raccourci" })).toHaveFocus();
  });

  it.each([
    [
      { key: "d", code: "KeyD", metaKey: true },
      "Avec la touche Windows, seule la combinaison Ctrl+Win est autorisée (les autres sont réservées à Windows).",
    ],
    [{ key: "F12", code: "F12", ctrlKey: true }, "F12 est réservée par Windows : choisissez une autre touche."],
    [{ key: "k", code: "KeyK", ctrlKey: true, altKey: true }, "Ctrl+Alt sert à écrire des caractères (AltGr) : choisissez une autre combinaison."],
  ])("rejects %o", async (event, message) => {
    const { bridge, user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    fireEvent.keyDown(capture, event);
    expect(screen.getByText(message)).toBeInTheDocument();
    expect(capture).toHaveAttribute("aria-invalid", "true");
    expect(savedSettings(bridge)).toHaveLength(0);
  });

  it("captures Ctrl+Win and Alt+Space 2-key shortcuts and rejects bare Win on release", async () => {
    const { bridge, user } = await openSettings({ settings: { shortcut: "RightCtrl" }, state: { shortcut: "RightCtrl" } });
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });

    // Bare Win down -> pending, Win up -> rejected as windows-key.
    fireEvent.keyDown(capture, { key: "Meta", code: "MetaLeft", metaKey: true });
    expect(capture).toHaveTextContent("Win+…");
    fireEvent.keyUp(capture, { key: "Meta", code: "MetaLeft" });
    expect(screen.getByText(/seule la combinaison Ctrl\+Win est autorisée/)).toBeInTheDocument();

    // Ctrl + Win captures immediately.
    fireEvent.keyDown(capture, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyDown(capture, { key: "Meta", code: "MetaLeft", ctrlKey: true, metaKey: true });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("Ctrl+Win"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Ctrl+Win");

    // Alt + Space captures immediately.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture2 = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    fireEvent.keyDown(capture2, { key: "Alt", code: "AltLeft", altKey: true });
    fireEvent.keyDown(capture2, { key: " ", code: "Space", altKey: true });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("Alt+Space"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Alt+Espace");
  });

  it("rejects bare modifiers and cancels with Escape", async () => {
    const { bridge, user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    fireEvent.keyDown(capture, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyUp(capture, { key: "Control", code: "ControlLeft" });
    expect(
      screen.getByText("Ajoutez une touche principale : une lettre, un chiffre, Espace ou une touche de fonction."),
    ).toBeInTheDocument();
    fireEvent.keyDown(capture, { key: "Escape", code: "Escape" });
    expect(screen.queryByRole("textbox", { name: "Nouvelle combinaison" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Modifier le raccourci" })).toHaveFocus();
    expect(savedSettings(bridge)).toHaveLength(0);
  });

  it("keeps the old shortcut when the native side refuses the new one", async () => {
    const { bridge, user } = await openSettings();
    bridge.handlers.save_settings = () => {
      throw {
        code: "shortcut",
        message: "Le raccourci n'a pas pu être enregistré (HotKey already registered). L'ancien est conservé.",
      };
    };
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Nouvelle combinaison" }), {
      key: "J",
      code: "KeyJ",
      ctrlKey: true,
      shiftKey: true,
    });
    const error = await screen.findByText(/Le raccourci n’a pas pu être enregistré/);
    expect(error).toHaveTextContent(
      "Le raccourci n’a pas pu être enregistré. Cette combinaison est peut-être déjà utilisée par Windows ou par une autre application. L’ancien raccourci reste actif : Ctrl+Win.",
    );
    // The technical reason from the hotkey layer is not shown.
    expect(error).not.toHaveTextContent("HotKey");
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Ctrl+Win");
  });

  it("lets Tab leave the capture field (no keyboard trap)", async () => {
    const { user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    await user.tab();
    expect(screen.queryByRole("textbox", { name: "Nouvelle combinaison" })).not.toBeInTheDocument();
  });

  it("lists microphones and flags a missing chosen one", async () => {
    await openSettings({ settings: { microphone: { kind: "named", id: "gone", name: "Micro Bluetooth" } } });
    const select = screen.getByRole("combobox", { name: "Micro" });
    await within(select).findByRole("option", { name: "Casque USB" });
    expect(within(select).getByRole("option", { name: "Micro par défaut de Windows (Réseau de microphones)" })).toBeInTheDocument();
    expect(within(select).getByRole("option", { name: "Micro Bluetooth (introuvable)" })).toBeInTheDocument();
    expect(screen.getByText(/Ce micro n’est pas branché/)).toBeInTheDocument();
  });

  it("links to the microphone privacy settings when Windows denies access", async () => {
    const { bridge, user } = await openSettings();
    bridge.handlers.start_mic_test = () => {
      throw { code: "mic-access-denied", message: "Accès au micro refusé par Windows." };
    };
    await user.click(screen.getByRole("button", { name: "Tester le micro" }));
    await user.click(await screen.findByRole("button", { name: "Ouvrir les réglages de confidentialité du micro" }));
    expect(bridge.invoke).toHaveBeenCalledWith("open_mic_privacy_settings");
  });

  it("shows the access status without secrets and can clear it", async () => {
    const { bridge, user } = await openSettings();
    const access = screen.getByTestId("access-summary");
    expect(access).toHaveTextContent("Accès configuré");
    expect(access).toHaveTextContent("Mémorisé sur ce PC, chiffré pour votre compte Windows");
    expect(access).toHaveTextContent("speech.example.test:443");
    await user.click(screen.getByRole("button", { name: "Retirer l’accès" }));
    expect(bridge.invoke).toHaveBeenCalledWith("clear_access");
    expect(await screen.findByText("Aucun accès configuré")).toBeInTheDocument();
  });

  it("withdraws consent immediately", async () => {
    const { bridge, user } = await openSettings();
    const consent = screen.getByRole("switch", { name: "Dictée avec Rambler (Google)" });
    expect(consent).toBeChecked();
    expect(consent).toHaveAccessibleDescription(/Votre voix est transmise à Google pendant que vous parlez/);
    await user.click(consent);
    expect(bridge.invoke).toHaveBeenCalledWith("set_consent", { enabled: false });
    await waitFor(() => expect(consent).not.toBeChecked());
  });

  it("clears the recent results now", async () => {
    const now = Date.now();
    const { bridge, user } = await openSettings({
      state: { draft: { take: 1, createdAtMs: now, expiresAtMs: now + 60_000, complete: true }, recentCount: 2 },
    });
    await user.click(screen.getByRole("button", { name: "Effacer maintenant" }));
    expect(bridge.invoke).toHaveBeenCalledWith("clear_draft");
    await waitFor(() => expect(liveRegion()).toHaveTextContent("Textes récents effacés."));
    expect(screen.getByRole("button", { name: "Effacer maintenant" })).toBeDisabled();
  });

  it("keeps a setting that applied but could not be written to disk", async () => {
    const { bridge, user } = await openSettings();
    bridge.handlers.save_settings = () => {
      throw { code: "save-failed", message: "Les réglages s'appliquent mais n'ont pas pu être enregistrés sur le disque." };
    };
    const sound = screen.getByRole("switch", { name: "Son de début et de fin" });
    await user.click(sound);
    expect(
      await screen.findByText("Les réglages s'appliquent mais n'ont pas pu être enregistrés sur le disque."),
    ).toBeInTheDocument();
    expect(sound).toBeChecked();
  });

  it("registers the launch at startup", async () => {
    const { bridge, user } = await openSettings();
    const startup = screen.getByRole("switch", { name: "Démarrer avec Windows" });
    expect(startup).not.toBeChecked();
    await user.click(startup);
    expect(bridge.invoke).toHaveBeenCalledWith("set_launch_at_startup", { enabled: true });
    await waitFor(() => expect(startup).toBeChecked());
    expect(savedSettings(bridge)).toHaveLength(0);
  });

  it("explains that the portable edition never registers itself", async () => {
    const { bridge, user } = await openSettings();
    bridge.handlers.set_launch_at_startup = () => {
      throw { code: "portable", message: "Édition portable." };
    };
    const startup = screen.getByRole("switch", { name: "Démarrer avec Windows" });
    await user.click(startup);
    expect(await screen.findByText(/L’édition portable ne s’inscrit jamais au démarrage de ce PC/)).toBeInTheDocument();
    expect(startup).not.toBeChecked();
    expect(startup).toBeDisabled();
  });

  it("reaches the history and the guided tour from Confidentialité", async () => {
    const { user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Revoir la prise en main" }));
    expect(
      screen.getByRole("heading", { level: 1, name: "Votre voix est transmise à Google pendant que vous parlez" }),
    ).toHaveFocus();
  });

  it("offers the hybrid smart gesture and saves it", async () => {
    const { bridge, user } = await openSettings();
    const smart = screen.getByRole("radio", { name: "Intelligent (maintenir ou appui court)" });
    expect(smart).toHaveAccessibleDescription(
      /Un appui court laisse le micro ouvert\s; un appui maintenu s’arrête au relâchement\./,
    );
    await user.click(smart);
    await waitFor(() => expect(lastSaved(bridge)?.gesture).toBe("smart"));
    expect(smart).toBeChecked();
  });

  it("lets the user pick the Windows audio processing and microphone reactivity modes", async () => {
    const { bridge, user } = await openSettings();
    const audioGroup = screen.getByRole("group", { name: "Traitement audio Windows" });
    const speech = within(audioGroup).getByRole("radio", { name: "Voix Windows (recommandé)" });
    const raw = within(audioGroup).getByRole("radio", { name: "Signal brut (micro USB / XLR)" });
    expect(speech).toBeChecked();
    await user.click(raw);
    await waitFor(() => expect(lastSaved(bridge)?.micAudioMode).toBe("raw"));

    const group = screen.getByRole("group", { name: "Réactivité du micro" });
    const warm = within(group).getByRole("radio", { name: /Prêt 20\s+s après dictée \(recommandé\)/ });
    const preRoll = within(group).getByRole("radio", { name: /Pré-tampon instantané \(300\s+ms en mémoire\)/ });
    const onDemand = within(group).getByRole("radio", { name: "À la demande" });
    expect(warm).toBeChecked();
    expect(warm).toHaveAccessibleDescription(/Bluetooth/);
    expect(preRoll).toHaveAccessibleDescription(/suspendu automatiquement en Bluetooth/);

    await user.click(preRoll);
    await waitFor(() => expect(lastSaved(bridge)?.micWarmMode).toBe("pre-roll"));
    await user.click(onDemand);
    await waitFor(() => expect(lastSaved(bridge)?.micWarmMode).toBe("on-demand"));
  });

  it("offers 1-click shortcut preset pills and captures single-key Push-to-Talk shortcuts", async () => {
    const { bridge, user } = await openSettings();
    const presets = screen.getByRole("group", { name: "Raccourcis rapides" });
    expect(within(presets).getByRole("button", { name: "Ctrl+Win" })).toHaveAttribute("aria-pressed", "true");
    expect(within(presets).getByRole("button", { name: "Alt+Espace" })).toHaveAttribute("aria-pressed", "false");

    await user.click(within(presets).getByRole("button", { name: "Ctrl Droit" }));
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightCtrl"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Ctrl Droit");
    expect(within(presets).getByRole("button", { name: "Ctrl Droit" })).toHaveAttribute("aria-pressed", "true");

    await user.click(within(presets).getByRole("button", { name: "Verr Maj" }));
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("CapsLock"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Verr Maj");

    // Capturing AltRight solo on keyup saves RightAlt.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    fireEvent.keyDown(capture, { key: "Alt", code: "AltRight", altKey: true });
    fireEvent.keyUp(capture, { key: "Alt", code: "AltRight" });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightAlt"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Alt Droit");

    // Capturing CapsLock saves immediately on keydown.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Nouvelle combinaison" }), {
      key: "CapsLock",
      code: "CapsLock",
    });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("CapsLock"));
  });

  it("captures Windows AZERTY AltGr (synthetic ControlLeft + AltRight) cleanly without modifier-only rejection", async () => {
    const { bridge, user } = await openSettings();
    // Windows sends both keys at once, which a busy machine cannot promise here.
    const down = (field: HTMLElement, init: KeyboardEventInit): void => {
      const event = createEvent.keyDown(field, init);
      Object.defineProperty(event, "timeStamp", { value: 1000 });
      fireEvent(field, event);
    };
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });

    // Exact Windows AZERTY AltGr sequence: synthetic ControlLeft down -> AltRight (AltGraph) down -> ControlLeft up -> AltRight up.
    down(capture, { key: "Control", code: "ControlLeft", ctrlKey: true });
    down(capture, { key: "AltGraph", code: "AltRight", ctrlKey: true, altKey: true });
    expect(capture).toHaveTextContent("Alt Droit+…");
    fireEvent.keyUp(capture, { key: "Control", code: "ControlLeft" });
    expect(capture).toBeInTheDocument();
    expect(capture).not.toHaveAttribute("aria-invalid", "true");
    fireEvent.keyUp(capture, { key: "AltGraph", code: "AltRight" });

    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightAlt"));
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Alt Droit");
    expect(screen.queryByText(/Ajoutez une touche principale/)).not.toBeInTheDocument();

    // Also works when AltRight keyup arrives before the paired ControlLeft keyup.
    await user.click(screen.getByRole("button", { name: "Ctrl Droit" }));
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightCtrl"));
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture2 = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    down(capture2, { key: "Control", code: "ControlLeft", ctrlKey: true });
    down(capture2, { key: "Alt", code: "AltRight", ctrlKey: true, altKey: true, modifierAltGraph: true });
    fireEvent.keyUp(capture2, { key: "Alt", code: "AltRight", ctrlKey: true });
    fireEvent.keyUp(capture2, { key: "Control", code: "ControlLeft" });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightAlt"));

    // Real combos and AltGr+key rejection stay intact.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture3 = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    down(capture3, { key: "Control", code: "ControlLeft", ctrlKey: true });
    down(capture3, { key: "AltGraph", code: "AltRight", ctrlKey: true, altKey: true });
    fireEvent.keyDown(capture3, { key: "€", code: "KeyE", ctrlKey: true, altKey: true, modifierAltGraph: true });
    expect(screen.getByText(/Ctrl\+Alt sert à écrire des caractères/)).toBeInTheDocument();

    fireEvent.keyDown(capture3, { key: "Control", code: "ControlRight", ctrlKey: true });
    fireEvent.keyDown(capture3, { key: "Shift", code: "ShiftLeft", ctrlKey: true, shiftKey: true });
    fireEvent.keyDown(capture3, { key: "F2", code: "F2", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("Ctrl+Shift+F2"));

    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture4 = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    fireEvent.keyDown(capture4, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyDown(capture4, { key: "F2", code: "F2", ctrlKey: true });
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("Ctrl+F2"));
  });

  it("commits a shortcut preset pill immediately on first click while capturing", async () => {
    const { bridge, user } = await openSettings();
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    expect(capture).toHaveFocus();

    const presets = screen.getByRole("group", { name: "Raccourcis rapides" });
    const rightAltPreset = within(presets).getByRole("button", { name: "Alt Droit" });

    // Mousedown must preventDefault so the capture box does not blur & shift layout before click fires.
    const mouseDownAllowed = fireEvent.mouseDown(rightAltPreset);
    expect(mouseDownAllowed).toBe(false);
    expect(screen.getByRole("textbox", { name: "Nouvelle combinaison" })).toBeInTheDocument();

    fireEvent.click(rightAltPreset);
    await waitFor(() => expect(lastSaved(bridge)?.shortcut).toBe("RightAlt"));
    expect(screen.queryByRole("textbox", { name: "Nouvelle combinaison" })).not.toBeInTheDocument();
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Alt Droit");
  });

  it("pauses and resumes the native shortcut hook via set_shortcut_capture and updates held modifiers on partial keyup", async () => {
    const { bridge, user } = await openSettings();
    const captureCalls = () =>
      bridge.invoke.mock.calls
        .filter(([cmd]) => cmd === "set_shortcut_capture")
        .map(([, args]) => (args as { active: boolean }).active);

    expect(captureCalls()).toEqual([]);

    // Enter capture -> active: true.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    await waitFor(() => expect(captureCalls()).toEqual([true]));

    // Partial keyup updates displayed held modifiers instead of staying stale.
    fireEvent.keyDown(capture, { key: "Control", code: "ControlLeft", ctrlKey: true });
    fireEvent.keyDown(capture, { key: "Shift", code: "ShiftLeft", ctrlKey: true, shiftKey: true });
    expect(capture).toHaveTextContent("Ctrl+Maj+…");
    fireEvent.keyUp(capture, { key: "Shift", code: "ShiftLeft", ctrlKey: true, shiftKey: false });
    expect(capture).toHaveTextContent("Ctrl+…");

    // Cancel with Escape -> active: false.
    fireEvent.keyUp(capture, { key: "Control", code: "ControlLeft" });
    fireEvent.keyDown(capture, { key: "Escape", code: "Escape" });
    await waitFor(() => expect(captureCalls()).toEqual([true, false]));

    // Re-enter and blur -> active: true then active: false.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture2 = screen.getByRole("textbox", { name: "Nouvelle combinaison" });
    await waitFor(() => expect(captureCalls()).toEqual([true, false, true]));
    fireEvent.blur(capture2);
    await waitFor(() => expect(captureCalls()).toEqual([true, false, true, false]));
  });

  it("does not remount or re-enumerate microphones when re-opening Réglages", async () => {
    const { bridge, user } = await openSettings();
    await screen.findByRole("option", { name: "Casque USB" });
    const countBefore = bridge.invoke.mock.calls.filter(([cmd]) => cmd === "list_microphones").length;
    expect(countBefore).toBe(1);
    // Clicking Réglages again increments target.nonce without unmounting SettingsScreen.
    await user.click(screen.getByRole("button", { name: "Réglages" }));
    expect(bridge.invoke.mock.calls.filter(([cmd]) => cmd === "list_microphones")).toHaveLength(1);
  });

  it("adapts Settings on Linux Wayland: shows Wayland setup card, a11y notice, hides WASAPI & typing, falls back to IPC copy, and renders Super", async () => {
    const { bridge, user } = await openSettings({
      platform: {
        os: "linux",
        displayServer: "wayland",
        waylandInputMode: "clipboard-fallback",
        evdevReadable: false,
        uinputWritable: false,
        portalShortcutsAvailable: true,
        a11yEnabled: false,
      },
    });
    await screen.findByTestId("wayland-setup-card");
    const card = screen.getByTestId("wayland-setup-card");
    expect(card).toHaveTextContent("Copie automatique (Ctrl+V)");
    expect(card).toHaveTextContent("sudo sambler-setup-wayland enable");
    expect(card).toHaveTextContent("sudo sambler-setup-wayland disable");
    expect(screen.getByTestId("linux-a11y-notice")).toHaveTextContent(/AT-SPI2/);
    expect(screen.queryByRole("group", { name: "Traitement audio Windows" })).not.toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Pré-tampon instantané \(220\s*ms en mémoire\)/ })).toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: "Frappe caractère par caractère" })).not.toBeInTheDocument();
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("Ctrl+Super");
    const presets = screen.getByRole("group", { name: "Raccourcis rapides" });
    expect(within(presets).getByRole("button", { name: "Ctrl+Super" })).toHaveAttribute("aria-pressed", "true");
    expect(await axeViolations()).toEqual([]);

    // Copy command falls back to native IPC `copy_setup_command` when navigator.clipboard is unavailable.
    const origClipboard = navigator.clipboard;
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    await user.click(within(card).getByRole("button", { name: "Copier la commande" }));
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("copy_setup_command", {
        command: "sudo sambler-setup-wayland enable",
      }),
    );
    Object.defineProperty(navigator, "clipboard", { value: origClipboard, configurable: true });

    // Clicking "Vérifier à nouveau" refreshes platform info, hides the card once full mode is active, and restores focus.
    bridge.platform = {
      ...bridge.platform,
      waylandInputMode: "full",
      evdevReadable: true,
      uinputWritable: true,
    };
    await user.click(within(card).getByRole("button", { name: "Vérifier à nouveau" }));
    await waitFor(() => expect(screen.queryByTestId("wayland-setup-card")).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Réglages" })).toHaveFocus());
  });

  it("shows LinuxA11yNotice when AT-SPI2 bus is missing (a11yEnabled: null) and hides it when enabled (true)", async () => {
    const first = await openSettings({
      platform: {
        os: "linux",
        displayServer: "x11",
        waylandInputMode: "not-applicable",
        evdevReadable: false,
        uinputWritable: false,
        portalShortcutsAvailable: false,
        a11yEnabled: null,
      },
    });
    expect(await screen.findByTestId("linux-a11y-notice")).toHaveTextContent(/AT-SPI2/);
    first.unmount();

    await openSettings({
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
    expect(screen.queryByTestId("linux-a11y-notice")).not.toBeInTheDocument();
  });

  it("adapts Settings on macOS: shows permissions card, hides WASAPI, renders macOS presets and captures RightCmd/RightOption", async () => {
    const { bridge, user } = await openSettings({
      state: { shortcut: "Ctrl+Cmd" },
      settings: { shortcut: "Ctrl+Cmd" },
      platform: {
        os: "macos",
        displayServer: "macos",
        waylandInputMode: "not-applicable",
        evdevReadable: false,
        uinputWritable: false,
        portalShortcutsAvailable: false,
        a11yEnabled: null,
        accessibilityGranted: false,
        microphonePermission: "denied",
      },
    });

    const card = await screen.findByTestId("mac-permissions-card");
    expect(card).toHaveTextContent("Accessibilité");
    expect(card).toHaveTextContent("/Applications/Sambler.app");
    expect(card).toHaveTextContent("−");
    expect(card).toHaveTextContent("⌘V");
    expect(card).toHaveTextContent("Micro");
    expect(screen.queryByRole("group", { name: "Traitement audio Windows" })).not.toBeInTheDocument();
    expect(screen.getByRole("switch", { name: "Ouvrir à l’ouverture de session" })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "Suivre macOS" })).toBeInTheDocument();
    expect(screen.getByTestId("shortcut-value")).toHaveTextContent("⌃+⌘");

    // macOS uses "ce Mac" (never "ce PC") and accurately documents Typing multi-line paste fallback.
    const privacy = screen.getByRole("region", { name: "Confidentialité" });
    expect(within(privacy).getByRole("heading", { level: 3, name: "Ce qui reste sur ce Mac" })).toBeInTheDocument();
    expect(screen.getByTestId("mic-test")).toHaveTextContent(/sur ce Mac/);
    const typingRadio = screen.getByRole("radio", { name: "Frappe caractère par caractère" });
    expect(typingRadio).toHaveAccessibleDescription(/utilise automatiquement le collage/);

    const presets = screen.getByRole("group", { name: "Raccourcis rapides" });
    expect(within(presets).getByRole("button", { name: "⌃+⌘" })).toHaveAttribute("aria-pressed", "true");
    expect(within(presets).getByRole("button", { name: "⌥ droit" })).toBeInTheDocument();
    expect(within(presets).getByRole("button", { name: "⌘ droit" })).toBeInTheDocument();
    expect(within(presets).getByRole("button", { name: "⌥+Espace" })).toBeInTheDocument();
    expect(within(presets).getByRole("button", { name: "⌃ droit" })).toBeInTheDocument();
    expect(within(presets).queryByRole("button", { name: "Verr Maj" })).not.toBeInTheDocument();
    expect(await axeViolations()).toEqual([]);

    // Permission buttons invoke the native macOS System Settings commands.
    await user.click(within(card).getByRole("button", { name: "Ouvrir Accessibilité" }));
    expect(bridge.invoke).toHaveBeenCalledWith("open_accessibility_settings");
    await user.click(within(card).getByRole("button", { name: "Ouvrir Micro" }));
    expect(bridge.invoke).toHaveBeenCalledWith("open_mic_privacy_settings");

    // Re-checking hides the card once both permissions are granted, announces neutrally, and restores focus to the screen title.
    bridge.platform = {
      ...bridge.platform,
      accessibilityGranted: true,
      microphonePermission: "authorized",
    };
    await user.click(within(card).getByRole("button", { name: "Vérifier à nouveau" }));
    await waitFor(() => expect(screen.queryByTestId("mac-permissions-card")).not.toBeInTheDocument());
    await waitFor(() => expect(liveRegion()).toHaveTextContent("Autorisations macOS accordées : Sambler est prêt."));
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Réglages" })).toHaveFocus());

    // Returning to the window (focus / visibilitychange) auto-refreshes macOS permissions, announces, and recovers focus.
    bridge.platform = {
      ...bridge.platform,
      accessibilityGranted: true,
      microphonePermission: "denied",
    };
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    const micCard = await screen.findByTestId("mac-permissions-card");
    expect(micCard).toHaveTextContent("Micro");
    within(micCard).getByRole("button", { name: "Ouvrir Micro" }).focus();
    expect(within(micCard).getByRole("button", { name: "Ouvrir Micro" })).toHaveFocus();
    bridge.platform = {
      ...bridge.platform,
      accessibilityGranted: true,
      microphonePermission: "authorized",
    };
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await waitFor(() => expect(screen.queryByTestId("mac-permissions-card")).not.toBeInTheDocument());
    await waitFor(() => expect(liveRegion()).toHaveTextContent("Autorisations macOS accordées : Sambler est prêt."));
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Réglages" })).toHaveFocus());

    // Option+Shift+A on AZERTY macOS (key: "Æ", code: "KeyQ") is rejected with a macOS explanation instead of saving Alt+Shift+Q.
    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const captureOption = screen.getByTestId("shortcut-capture");
    fireEvent.keyDown(captureOption, { key: "Æ", code: "KeyQ", altKey: true, shiftKey: true });
    expect(
      screen.getByText(
        "Avec Option sur macOS, les lettres produisent des caractères spéciaux. Utilisez ⌃+⌘, ⌥ droit, ⌥+Espace ou ⌃+⇧+<lettre>.",
      ),
    ).toBeInTheDocument();
    expect(bridge.settings.shortcut).toBe("Ctrl+Cmd");

    // Capturing MetaRight commits RightCmd and capturing AltRight commits RightOption.
    fireEvent.keyDown(captureOption, { key: "Meta", code: "MetaRight", metaKey: true });
    fireEvent.keyUp(captureOption, { key: "Meta", code: "MetaRight", metaKey: false });
    await waitFor(() => expect(bridge.settings.shortcut).toBe("RightCmd"));

    await user.click(screen.getByRole("button", { name: "Modifier le raccourci" }));
    const capture2 = screen.getByTestId("shortcut-capture");
    fireEvent.keyDown(capture2, { key: "Alt", code: "AltRight", altKey: true });
    fireEvent.keyUp(capture2, { key: "Alt", code: "AltRight", altKey: false });
    await waitFor(() => expect(bridge.settings.shortcut).toBe("RightOption"));
  });

  it("has no detectable accessibility violations", async () => {
    await openSettings();
    await screen.findByRole("option", { name: "Casque USB" });
    expect(await axeViolations()).toEqual([]);
  });
});
