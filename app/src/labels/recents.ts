// Localized copy for the Recents list (no dictated text here: only part
// statuses, times and counts).

import type { Locale } from "../i18n/locale";
import type { PartStatus } from "../ipc/contract";
import { SAFETY_BLOCK_TEXT, safetyBlockCopy } from "./fr";

export type GapKind = Exclude<PartStatus, "admitted">;

/** Inline marker, read with brackets by screen readers: "[passage manquant]" / "[missing passage]". */
export const GAP_LABELS: Record<GapKind, string> = {
  missing: "passage manquant",
  "needs-review": "à revoir",
  blocked: "bloqué",
  "no-text": "aucun texte obtenu",
};

export const GAP_LABELS_EN: Record<GapKind, string> = {
  missing: "missing passage",
  "needs-review": "needs review",
  blocked: "blocked",
  "no-text": "no text recognized",
};

export const GAP_HELP: Record<GapKind, string> = {
  missing: "perdu lors d’une coupure ; il faut le redicter.",
  "needs-review": "reconnaissance incertaine, exclue de l’insertion automatique.",
  blocked: SAFETY_BLOCK_TEXT,
  "no-text": "aucune parole reconnue sur ce passage.",
};

export function gapLabel(kind: GapKind, locale: Locale = "fr"): string {
  return locale === "en" ? GAP_LABELS_EN[kind] : GAP_LABELS[kind];
}

export function gapHelp(kind: GapKind, locale: Locale = "fr"): string {
  if (locale === "en") {
    switch (kind) {
      case "missing":
        return "lost during an interruption; needs to be dictated again.";
      case "needs-review":
        return "uncertain recognition, excluded from automatic insertion.";
      case "blocked":
        return safetyBlockCopy("en").text;
      case "no-text":
        return "no speech recognized for this passage.";
    }
  }
  return GAP_HELP[kind];
}

const clocks: Record<Locale, Intl.DateTimeFormat> = {
  fr: new Intl.DateTimeFormat("fr-FR", { hour: "2-digit", minute: "2-digit" }),
  en: new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" }),
};

/** "À l’instant" / "Just now", "Il y a 3 min" / "3 min ago", then clock time. */
export function recentTime(createdAtMs: number, now = Date.now(), locale: Locale = "fr"): string {
  const age = now - createdAtMs;
  if (age < 60_000) return locale === "en" ? "Just now" : "À l’instant";
  if (age < 60 * 60_000) {
    const mins = Math.floor(age / 60_000);
    return locale === "en" ? `${mins} min ago` : `Il y a ${mins} min`;
  }
  return clocks[locale].format(new Date(createdAtMs));
}

/** Coarse countdown for a list row: "Effacé dans 9 min" / "Cleared in 9 min". */
export function recentExpiry(expiresAtMs: number, now = Date.now(), locale: Locale = "fr"): string {
  const left = Math.max(0, expiresAtMs - now);
  if (locale === "en") {
    if (left <= 0) return "Expired";
    if (left < 60_000) return `Cleared in ${Math.ceil(left / 1000)} s`;
    return `Cleared in ${Math.ceil(left / 60_000)} min`;
  }
  if (left <= 0) return "Expiré";
  if (left < 60_000) return `Effacé dans ${Math.ceil(left / 1000)} s`;
  return `Effacé dans ${Math.ceil(left / 60_000)} min`;
}

export function recentCountText(count: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (count === 0) return "No recent text.";
    return count === 1 ? "1 recent text." : `${count} recent texts.`;
  }
  if (count === 0) return "Aucun texte récent.";
  return count === 1 ? "1 texte récent." : `${count} textes récents.`;
}

export function minutesText(minutes: number, _locale: Locale = "fr"): string {
  return minutes === 1 ? "1 minute" : `${minutes} minutes`;
}
