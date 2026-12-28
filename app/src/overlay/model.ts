// What the floating dictation bar shows for a `sambler://state` change. Pure
// and text-free: built from phases and outcome kinds only, never from
// dictated text (the bar calls no command and never receives any).

import type { Locale } from "../i18n/locale";
import type { PlatformOs, TakeId, TakeOutcome, UiState } from "../ipc/contract";

/** How long a text outcome stays on screen before fading out (the fade adds ~0.35 s). */
export const FLASH_MS = 2500;
/** Compact checkmark-only "Inséré" flash is brisker and more discreet. */
export const INSERTED_FLASH_MS = 1350;
/** Warn in the last 30 seconds of the 5-minute limit. */
export const LIMIT_WARNING_MS = 4.5 * 60_000;

export type FlashTone = "success" | "info" | "neutral" | "warning" | "error";
export type FlashIcon = "check" | "inbox" | "empty" | "cancel" | "warning" | "error" | "lock" | "mic-off";

export interface Flash {
  tone: FlashTone;
  icon: FlashIcon;
  /** A few localized words, never dictated text. */
  label: string;
}

export const OVERLAY_PHASE_LABELS: Record<Locale, { preparing: string; listening: string; finalizing: string }> = {
  fr: { preparing: "Préparation", listening: "Écoute", finalizing: "Traitement" },
  en: { preparing: "Preparing", listening: "Listening", finalizing: "Processing" },
};

export type OverlayView =
  | { kind: "hidden" }
  | { kind: "preparing" }
  | { kind: "listening"; take: TakeId | null; startedAt: number; toSambler: boolean }
  | { kind: "finalizing" }
  | { kind: "outcome"; flash: Flash; until: number };

export const HIDDEN: OverlayView = { kind: "hidden" };

function detectOverlayOs(): PlatformOs {
  if (typeof navigator !== "undefined" && /Mac/i.test(navigator.platform || navigator.userAgent || "")) {
    return "macos";
  }
  return "windows";
}

export function flashFor(outcome: TakeOutcome, locale: Locale = "fr", os: PlatformOs = detectOverlayOs()): Flash {
  const en = locale === "en";
  switch (outcome.kind) {
    case "inserted":
      return { tone: "success", icon: "check", label: en ? "Inserted" : "Inséré" };
    case "copied-to-clipboard":
    case "waiting-for-field": {
      if (outcome.kind === "waiting-for-field" && !outcome.copied) {
        return { tone: "info", icon: "inbox", label: en ? "Go back to the field" : "Revenez dans le champ" };
      }
      const pasteKey = os === "macos" ? "⌘V" : "Ctrl+V";
      return {
        tone: "success",
        icon: "check",
        label: en ? `Copied — ${pasteKey}` : `Copié — ${pasteKey}`,
      };
    }
    case "inserted-partially":
      return { tone: "warning", icon: "warning", label: en ? "Check the field" : "Vérifiez le champ" };
    case "kept-in-sambler":
      return { tone: "info", icon: "inbox", label: en ? "Kept in Sambler" : "Texte dans Sambler" };
    case "no-text":
      return { tone: "neutral", icon: "empty", label: en ? "No text" : "Aucun texte" };
    case "cancelled":
      return { tone: "neutral", icon: "cancel", label: en ? "Cancelled" : "Annulé" };
    case "interrupted":
      if (outcome.reason.kind === "duration-limit") {
        return {
          tone: "info",
          icon: outcome.recovered ? "inbox" : "warning",
          label: en ? "Max duration reached" : "Durée maximale atteinte",
        };
      }
      if (outcome.reason.kind === "microphone" && outcome.reason.error.kind === "access-denied") {
        return {
          tone: "error",
          icon: "mic-off",
          label: en ? "Mic blocked by system" : "Micro bloqué par le système",
        };
      }
      return outcome.recovered
        ? { tone: "warning", icon: "inbox", label: en ? "Interrupted, text kept" : "Interrompue, texte gardé" }
        : { tone: "error", icon: "error", label: en ? "Dictation interrupted" : "Dictée interrompue" };
    case "refused": {
      const reason = outcome.reason;
      switch (reason.kind) {
        case "needs-consent":
          return { tone: "warning", icon: "lock", label: en ? "Dictation off" : "Dictée non activée" };
        case "needs-access":
          return { tone: "warning", icon: "lock", label: en ? "Rambler access required" : "Accès à Rambler requis" };
        case "unavailable":
          return { tone: "error", icon: "error", label: en ? "Unavailable" : "Indisponible" };
        case "protected-field":
          return { tone: "warning", icon: "lock", label: en ? "Protected field" : "Champ protégé" };
        case "session-locked":
          return { tone: "warning", icon: "lock", label: en ? "Session locked" : "Session verrouillée" };
        case "busy":
          return { tone: "warning", icon: "warning", label: en ? "Too soon: say it again" : "Trop tôt : redites-la" };
        case "uncertain-target":
          return { tone: "warning", icon: "warning", label: en ? "Unsupported field" : "Champ non pris en charge" };
        case "pending-draft":
          return { tone: "info", icon: "inbox", label: en ? "Text waiting" : "Un texte attend" };
        case "microphone":
          switch (reason.error.kind) {
            case "access-denied":
              return {
                tone: "error",
                icon: "mic-off",
                label: en ? "Mic blocked by system" : "Micro bloqué par le système",
              };
            case "not-found":
              return { tone: "error", icon: "mic-off", label: en ? "Mic not found" : "Micro introuvable" };
            case "no-input":
              return { tone: "error", icon: "mic-off", label: en ? "No microphone" : "Aucun micro" };
            default:
              return { tone: "error", icon: "mic-off", label: en ? "Mic unavailable" : "Micro indisponible" };
          }
      }
    }
  }
}

/**
 * What an outcome means for the dictated text, for themes that colour the bar
 * by meaning rather than by severity (Verre et aurore: jade, saffron, red;
 * Doux et rond: menthe, beurre, rose, brume).
 * Always shown with the flash's icon and words, never by colour alone.
 */
export type OutcomeMeaning = "inserted" | "copied" | "kept" | "neutral" | "refused" | "error";

export function outcomeMeaning(outcome: TakeOutcome): OutcomeMeaning {
  switch (outcome.kind) {
    case "inserted":
      return "inserted";
    case "copied-to-clipboard":
      return "copied";
    case "waiting-for-field":
      return outcome.copied ? "copied" : "kept";
    case "inserted-partially":
    case "kept-in-sambler":
      return "kept";
    case "no-text":
    case "cancelled":
      return "neutral";
    case "interrupted":
      if (outcome.reason.kind === "microphone" && outcome.reason.error.kind === "access-denied") return "error";
      return outcome.recovered ? "kept" : "error";
    case "refused":
      return outcome.reason.kind === "microphone" || outcome.reason.kind === "unavailable" ? "error" : "refused";
  }
}

function outcomeKey(state: UiState): string {
  return state.lastOutcome ? JSON.stringify(state.lastOutcome) : "";
}

/**
 * The next view after a state event. An initial idle snapshot with no fresh
 * `outcomeSeq` (`previous === null` and `outcomeSeq` absent or 0) never flashes
 * an old outcome; a fresh runtime outcome (`outcomeSeq` incremented, even on
 * first launch or repeated identical refusals) or a take that ends flashes it.
 */
export function nextView(current: OverlayView, previous: UiState | null, next: UiState, now: number): OverlayView {
  switch (next.phase.kind) {
    case "preparing":
      return current.kind === "preparing" ? current : { kind: "preparing" };
    case "listening": {
      const sameTake = current.kind === "listening" && current.take === next.take;
      const startedAt =
        next.listeningStartedAtMs != null
          ? next.listeningStartedAtMs
          : sameTake
            ? current.startedAt
            : now - Math.max(0, next.listeningMs ?? 0);
      const toSambler = next.destination === "sambler";
      if (sameTake && current.startedAt === startedAt && current.toSambler === toSambler) {
        return current;
      }
      return {
        kind: "listening",
        take: next.take,
        startedAt,
        toSambler,
      };
    }
    case "finalizing":
      return current.kind === "finalizing" ? current : { kind: "finalizing" };
    case "idle": {
      if (next.lastOutcome) {
        const seqAdvanced = next.outcomeSeq != null && next.outcomeSeq > (previous?.outcomeSeq ?? 0);
        const legacyChanged =
          previous !== null &&
          (previous.phase.kind !== "idle" || outcomeKey(previous) !== outcomeKey(next));
        if (seqAdvanced || legacyChanged) {
          const duration = next.lastOutcome.kind === "inserted" ? INSERTED_FLASH_MS : FLASH_MS;
          return { kind: "outcome", flash: flashFor(next.lastOutcome, next.uiLanguage ?? "fr"), until: now + duration };
        }
      }
      return expire(current, now);
    }
  }
}

/** An outcome past its time becomes hidden; anything else is kept. */
export function expire(view: OverlayView, now: number): OverlayView {
  return view.kind === "outcome" && now >= view.until ? HIDDEN : view;
}

/** "0:07", "4:31". */
export function clock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}
