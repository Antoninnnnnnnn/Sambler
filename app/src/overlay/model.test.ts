import { describe, expect, it } from "vitest";
import type { TakeOutcome, UiState } from "../ipc/contract";
import { uiState } from "../test/fakeBridge";
import {
  clock,
  expire,
  FLASH_MS,
  flashFor,
  HIDDEN,
  INSERTED_FLASH_MS,
  nextView,
  outcomeMeaning,
  type OutcomeMeaning,
  type OverlayView,
} from "./model";

const idle = (patch: Partial<UiState> = {}) => uiState(patch);
const listening = (take: number, listeningMs = 0, patch: Partial<UiState> = {}) =>
  uiState({ phase: { kind: "listening" }, take, listeningMs, destination: "field", ...patch });

describe("overlay state mapping", () => {
  it("shows nothing for the first, idle state, even with an old outcome", () => {
    expect(nextView(HIDDEN, null, idle({ lastOutcome: { kind: "inserted" } }), 0)).toEqual(HIDDEN);
  });

  it("listens from the first event of a take, timing from listeningMs", () => {
    const view = nextView(HIDDEN, idle(), listening(4, 1500), 10_000);
    expect(view).toEqual({ kind: "listening", take: 4, startedAt: 8_500, toSambler: false });
    // Later events of the same take keep the start time.
    expect(nextView(view, listening(4, 1500), listening(4, 9000), 20_000)).toEqual(view);
    // A new take restarts it.
    expect(nextView(view, listening(4), listening(5, 0, { destination: "sambler" }), 30_000)).toEqual({
      kind: "listening",
      take: 5,
      startedAt: 30_000,
      toSambler: true,
    });
  });

  it("maps preparing and finalizing", () => {
    expect(nextView(HIDDEN, idle(), uiState({ phase: { kind: "preparing" }, take: 1 }), 0)).toEqual({ kind: "preparing" });
    expect(nextView(HIDDEN, listening(1), uiState({ phase: { kind: "finalizing" }, take: 1 }), 0)).toEqual({
      kind: "finalizing",
    });
  });

  it("flashes inserted briskly and text outcomes for 2.5 s", () => {
    const finalizing = uiState({ phase: { kind: "finalizing" }, take: 1 });
    const inserted = nextView({ kind: "finalizing" }, finalizing, idle({ lastOutcome: { kind: "inserted" } }), 1000);
    expect(inserted).toEqual({
      kind: "outcome",
      flash: { tone: "success", icon: "check", label: "Inséré" },
      until: 1000 + INSERTED_FLASH_MS,
    });
    expect(expire(inserted, 1000 + INSERTED_FLASH_MS - 1)).toBe(inserted);
    expect(expire(inserted, 1000 + INSERTED_FLASH_MS)).toEqual(HIDDEN);

    const kept = nextView(
      { kind: "finalizing" },
      finalizing,
      idle({ lastOutcome: { kind: "kept-in-sambler", reason: { kind: "sambler-destination" } } }),
      2000,
    );
    expect(kept).toEqual({
      kind: "outcome",
      flash: { tone: "info", icon: "inbox", label: "Texte dans Sambler" },
      until: 2000 + FLASH_MS,
    });
    expect(expire(kept, 2000 + FLASH_MS - 1)).toBe(kept);
    const copied = nextView(
      { kind: "finalizing" },
      finalizing,
      idle({ lastOutcome: { kind: "copied-to-clipboard" } }),
      3000,
    );
    expect(copied).toEqual({
      kind: "outcome",
      flash: { tone: "success", icon: "check", label: "Copié — Ctrl+V" },
      until: 3000 + FLASH_MS,
    });
    expect(flashFor({ kind: "copied-to-clipboard" }, "en")).toEqual({
      tone: "success",
      icon: "check",
      label: "Copied — Ctrl+V",
    });
  });

  it("flashes the same outcome twice in a row (two takes)", () => {
    const outcome: TakeOutcome = { kind: "inserted" };
    let view: OverlayView = HIDDEN;
    view = nextView(view, idle({ lastOutcome: outcome }), listening(2), 0);
    view = nextView(view, listening(2), idle({ lastOutcome: outcome }), 100);
    expect(view.kind).toBe("outcome");
  });

  it("flashes a refusal that never started a take, but not unrelated changes", () => {
    const before = idle();
    const refused = idle({ lastOutcome: { kind: "refused", reason: { kind: "protected-field" } } });
    const view = nextView(HIDDEN, before, refused, 0);
    expect(view).toMatchObject({ kind: "outcome", flash: { label: "Champ protégé", icon: "lock" } });
    // An availability change while idle keeps what is shown.
    const unavailable = { ...refused, availability: { kind: "unavailable" as const, reason: "network" as const } };
    expect(nextView(view, refused, unavailable, 100)).toBe(view);
    expect(nextView(HIDDEN, refused, unavailable, 100)).toEqual(HIDDEN);
  });

  it("flashes a first-launch refusal and repeated identical refusals via outcomeSeq", () => {
    const protectedOutcome: TakeOutcome = { kind: "refused", reason: { kind: "protected-field" } };
    // First-launch refusal (previous is null, but outcomeSeq > 0): MUST flash!
    const first = idle({ lastOutcome: protectedOutcome, outcomeSeq: 1 });
    const view1 = nextView(HIDDEN, null, first, 1000);
    expect(view1).toMatchObject({ kind: "outcome", flash: { label: "Champ protégé", icon: "lock" }, until: 1000 + FLASH_MS });

    // Unrelated idle update with the same outcomeSeq does NOT re-flash.
    const unrelated = { ...first, shortcut: "RightCtrl" };
    expect(nextView(HIDDEN, first, unrelated, 5000)).toEqual(HIDDEN);

    // Repeated identical refusal with bumped outcomeSeq flashes again!
    const second = idle({ lastOutcome: protectedOutcome, outcomeSeq: 2 });
    const view2 = nextView(HIDDEN, unrelated, second, 6000);
    expect(view2).toMatchObject({ kind: "outcome", flash: { label: "Champ protégé", icon: "lock" }, until: 6000 + FLASH_MS });
  });

  it("prefers listeningStartedAtMs over ticking listeningMs", () => {
    const started = uiState({
      phase: { kind: "listening" },
      take: 8,
      listeningMs: null,
      listeningStartedAtMs: 50_000,
      destination: "field",
    });
    const view = nextView(HIDDEN, idle(), started, 52_300);
    expect(view).toEqual({ kind: "listening", take: 8, startedAt: 50_000, toSambler: false });
    // Staying in listening on the same take returns the exact same view reference.
    expect(nextView(view, started, { ...started, listeningMs: 3000 }, 53_000)).toBe(view);
  });

  it.each<[string, TakeOutcome, string, string]>([
    ["inserted", { kind: "inserted" }, "Inséré", "success"],
    ["copied-to-clipboard", { kind: "copied-to-clipboard" }, "Copié — Ctrl+V", "success"],
    ["waiting, copied", { kind: "waiting-for-field", copied: true }, "Copié — Ctrl+V", "success"],
    ["waiting, not copied", { kind: "waiting-for-field", copied: false }, "Revenez dans le champ", "info"],
    ["inserted-partially", { kind: "inserted-partially" }, "Vérifiez le champ", "warning"],
    ["kept / uncertain target", { kind: "kept-in-sambler", reason: { kind: "uncertain-target", reason: "terminal" } }, "Texte dans Sambler", "info"],
    ["kept / destination", { kind: "kept-in-sambler", reason: { kind: "sambler-destination" } }, "Texte dans Sambler", "info"],
    ["no-text", { kind: "no-text" }, "Aucun texte", "neutral"],
    ["cancelled", { kind: "cancelled" }, "Annulé", "neutral"],
    ["interrupted, recovered", { kind: "interrupted", reason: { kind: "network" }, recovered: true }, "Interrompue, texte gardé", "warning"],
    ["interrupted, lost", { kind: "interrupted", reason: { kind: "timeout" }, recovered: false }, "Dictée interrompue", "error"],
    ["interrupted, duration", { kind: "interrupted", reason: { kind: "duration-limit" }, recovered: true }, "Durée maximale atteinte", "info"],
    ["interrupted, mic denied", { kind: "interrupted", reason: { kind: "microphone", error: { kind: "access-denied" } }, recovered: false }, "Micro bloqué par le système", "error"],
    ["unavailable", { kind: "refused", reason: { kind: "unavailable", reason: "network" } }, "Indisponible", "error"],
    ["needs consent", { kind: "refused", reason: { kind: "needs-consent" } }, "Dictée non activée", "warning"],
    ["needs access", { kind: "refused", reason: { kind: "needs-access" } }, "Accès à Rambler requis", "warning"],
    ["protected", { kind: "refused", reason: { kind: "protected-field" } }, "Champ protégé", "warning"],
    ["session locked", { kind: "refused", reason: { kind: "session-locked" } }, "Session verrouillée", "warning"],
    ["uncertain (legacy)", { kind: "refused", reason: { kind: "uncertain-target", reason: "elevated" } }, "Champ non pris en charge", "warning"],
    ["mic not found", { kind: "refused", reason: { kind: "microphone", error: { kind: "not-found" } } }, "Micro introuvable", "error"],
    ["no mic", { kind: "refused", reason: { kind: "microphone", error: { kind: "no-input" } } }, "Aucun micro", "error"],
    ["mic timeout", { kind: "refused", reason: { kind: "microphone", error: { kind: "open-timeout" } } }, "Micro indisponible", "error"],
  ])("labels %s in a few words", (_name, outcome, label, tone) => {
    const flash = flashFor(outcome);
    expect(flash.label).toBe(label);
    expect(flash.tone).toBe(tone);
    // Fits the pill of the 420 px window.
    expect(flash.label.length).toBeLessThanOrEqual(28);
  });

  it.each<[string, TakeOutcome, OutcomeMeaning]>([
    ["inserted", { kind: "inserted" }, "inserted"],
    ["copied-to-clipboard", { kind: "copied-to-clipboard" }, "copied"],
    ["waiting, copied", { kind: "waiting-for-field", copied: true }, "copied"],
    ["waiting, not copied", { kind: "waiting-for-field", copied: false }, "kept"],
    ["inserted-partially", { kind: "inserted-partially" }, "kept"],
    ["kept", { kind: "kept-in-sambler", reason: { kind: "incomplete" } }, "kept"],
    ["no-text", { kind: "no-text" }, "neutral"],
    ["cancelled", { kind: "cancelled" }, "neutral"],
    ["interrupted, recovered", { kind: "interrupted", reason: { kind: "network" }, recovered: true }, "kept"],
    ["interrupted, lost", { kind: "interrupted", reason: { kind: "timeout" }, recovered: false }, "error"],
    ["duration, recovered", { kind: "interrupted", reason: { kind: "duration-limit" }, recovered: true }, "kept"],
    ["duration, lost", { kind: "interrupted", reason: { kind: "duration-limit" }, recovered: false }, "error"],
    ["mic denied mid-take", { kind: "interrupted", reason: { kind: "microphone", error: { kind: "access-denied" } }, recovered: true }, "error"],
    ["needs consent", { kind: "refused", reason: { kind: "needs-consent" } }, "refused"],
    ["protected", { kind: "refused", reason: { kind: "protected-field" } }, "refused"],
    ["session locked", { kind: "refused", reason: { kind: "session-locked" } }, "refused"],
    ["pending draft (legacy)", { kind: "refused", reason: { kind: "pending-draft" } }, "refused"],
    ["unavailable", { kind: "refused", reason: { kind: "unavailable", reason: "network" } }, "error"],
    ["no mic", { kind: "refused", reason: { kind: "microphone", error: { kind: "no-input" } } }, "error"],
  ])("tells what %s means for the text", (_name, outcome, meaning) => {
    expect(outcomeMeaning(outcome)).toBe(meaning);
  });

  it("formats the clock", () => {
    expect(clock(0)).toBe("0:00");
    expect(clock(7_400)).toBe("0:07");
    expect(clock(271_000)).toBe("4:31");
  });
});
