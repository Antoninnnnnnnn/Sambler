// Localized copy for the history view (no entry text here).

import type { Locale } from "../i18n/locale";
import type { Language, RenderProfile } from "../ipc/contract";
import { LANGUAGE_LABELS, languageLabel, languageOption } from "./languages";

export const HISTORY_DAY_CHOICES = [1, 7, 30] as const;

export { LANGUAGE_LABELS };

/**
 * `lang` of dictated text. Undefined in automatic mode, where the language of
 * a take is not recorded: the text inherits the page language.
 */
export function textLang(language: Language): string | undefined {
  return languageOption(language).htmlLang;
}

export const PROFILE_LABELS: Record<RenderProfile, string> = { natural: "Naturel", faithful: "Fidèle" };
export const PROFILE_LABELS_EN: Record<RenderProfile, string> = { natural: "Natural", faithful: "Faithful" };

export function profileLabel(profile: RenderProfile, locale: Locale = "fr"): string {
  return locale === "en" ? PROFILE_LABELS_EN[profile] : PROFILE_LABELS[profile];
}

/** "Français · Naturel · Expire dans 6 jours" / "English · Natural · Expires in 6 days". */
export function entryMeta(
  language: Language,
  profile: RenderProfile,
  expiry: string,
  locale: Locale = "fr",
): string {
  return [
    language === "auto" ? null : languageLabel(language, locale),
    profileLabel(profile, locale),
    expiry,
  ]
    .filter((part) => part !== null)
    .join(" · ");
}

const FORMATTERS = {
  fr: {
    date: new Intl.DateTimeFormat("fr-FR", {
      weekday: "long",
      day: "numeric",
      month: "long",
      hour: "2-digit",
      minute: "2-digit",
    }),
    time: new Intl.DateTimeFormat("fr-FR", { hour: "2-digit", minute: "2-digit" }),
    day: new Intl.DateTimeFormat("fr-FR", { weekday: "long", day: "numeric", month: "long" }),
    dayWithYear: new Intl.DateTimeFormat("fr-FR", {
      weekday: "long",
      day: "numeric",
      month: "long",
      year: "numeric",
    }),
    number: new Intl.NumberFormat("fr-FR"),
    relative: new Intl.RelativeTimeFormat("fr-FR", { numeric: "auto" }),
  },
  en: {
    date: new Intl.DateTimeFormat("en-US", {
      weekday: "long",
      month: "long",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
    }),
    time: new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" }),
    day: new Intl.DateTimeFormat("en-US", { weekday: "long", month: "long", day: "numeric" }),
    dayWithYear: new Intl.DateTimeFormat("en-US", {
      weekday: "long",
      month: "long",
      day: "numeric",
      year: "numeric",
    }),
    number: new Intl.NumberFormat("en-US"),
    relative: new Intl.RelativeTimeFormat("en-US", { numeric: "auto" }),
  },
} as const;

export function formatEntryDate(ms: number, locale: Locale = "fr"): string {
  return FORMATTERS[locale].date.format(new Date(ms));
}

export function formatEntryTime(ms: number, locale: Locale = "fr"): string {
  return FORMATTERS[locale].time.format(new Date(ms));
}

/** Local calendar day of a timestamp, as a stable key. */
export function dayKey(ms: number): string {
  const date = new Date(ms);
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

/** "Aujourd’hui" / "Today", "Hier" / "Yesterday", or full calendar date. */
export function dayLabel(ms: number, now = Date.now(), locale: Locale = "fr"): string {
  const key = dayKey(ms);
  if (key === dayKey(now)) return locale === "en" ? "Today" : "Aujourd’hui";
  const yesterday = new Date(now);
  yesterday.setDate(yesterday.getDate() - 1);
  if (key === dayKey(yesterday.getTime())) return locale === "en" ? "Yesterday" : "Hier";
  const date = new Date(ms);
  const fmt = date.getFullYear() === new Date(now).getFullYear() ? FORMATTERS[locale].day : FORMATTERS[locale].dayWithYear;
  const text = fmt.format(date);
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export interface HistoryDay<T> {
  key: string;
  label: string;
  entries: T[];
}

/** Entries of the same local day together, days in order of first appearance (newest first). */
export function groupByDay<T extends { createdAtMs: number }>(
  entries: T[],
  now = Date.now(),
  locale: Locale = "fr",
): HistoryDay<T>[] {
  const days = new Map<string, HistoryDay<T>>();
  for (const entry of entries) {
    const key = dayKey(entry.createdAtMs);
    const day = days.get(key);
    if (day) day.entries.push(entry);
    else days.set(key, { key, label: dayLabel(entry.createdAtMs, now, locale), entries: [entry] });
  }
  return [...days.values()];
}

const UNSPACED_SCRIPT = /\p{Script=Han}|\p{Script=Hiragana}|\p{Script=Katakana}|\p{Script=Thai}/u;

interface WordSegment {
  isWordLike?: boolean;
}

interface WordSegmenter {
  segment(input: string): Iterable<WordSegment>;
}

interface IntlWithSegmenter {
  Segmenter?: new (locale: string | undefined, options: { granularity: "word" }) => WordSegmenter;
}

let wordSegmenter: WordSegmenter | undefined;

function getWordSegmenter(): WordSegmenter | null {
  if (typeof Intl === "undefined" || !("Segmenter" in Intl)) return null;
  if (!wordSegmenter) {
    const Ctor = (Intl as unknown as IntlWithSegmenter).Segmenter;
    if (!Ctor) return null;
    wordSegmenter = new Ctor(undefined, { granularity: "word" });
  }
  return wordSegmenter;
}

/** Words of a dictation, 0 when its text cannot be read. */
export function wordCount(text: string | null): number {
  if (!text) return 0;
  if (UNSPACED_SCRIPT.test(text)) {
    const segmenter = getWordSegmenter();
    if (segmenter) {
      let count = 0;
      for (const segment of segmenter.segment(text)) {
        if (segment.isWordLike) count += 1;
      }
      return count;
    }
  }
  return text.split(/\s+/).filter(Boolean).length;
}

export function wordsText(count: number, locale: Locale = "fr"): string {
  const formatted = FORMATTERS[locale].number.format(count);
  if (locale === "en") return count === 1 ? "1 word" : `${formatted} words`;
  return count === 1 ? "1 mot" : `${formatted} mots`;
}

/**
 * "6 dictées · 81 mots" / "6 dictations · 81 words".
 */
export function dayCountText(count: number, words: number, partial = false, locale: Locale = "fr"): string {
  if (locale === "en") {
    const dictations =
      count === 1
        ? `1 dictation${partial ? " shown" : ""}`
        : `${FORMATTERS.en.number.format(count)} dictations${partial ? " shown" : ""}`;
    return words > 0 ? `${dictations} · ${wordsText(words, locale)}` : dictations;
  }
  const dictations =
    count === 1 ? `1 dictée${partial ? " affichée" : ""}` : `${count} dictées${partial ? " affichées" : ""}`;
  return words > 0 ? `${dictations} · ${wordsText(words, locale)}` : dictations;
}

/** "Expire dans 6 jours" / "Expires in 6 days". */
export function formatExpiry(expiresAtMs: number, now = Date.now(), locale: Locale = "fr"): string {
  const left = expiresAtMs - now;
  const prefix = locale === "en" ? "Expires" : "Expire";
  if (left <= 60_000) return locale === "en" ? "Expires soon" : "Expire bientôt";
  const hours = left / 3_600_000;
  const rel = FORMATTERS[locale].relative;
  if (hours >= 24) return `${prefix} ${rel.format(Math.floor(hours / 24), "day")}`;
  if (hours >= 1) return `${prefix} ${rel.format(Math.floor(hours), "hour")}`;
  return `${prefix} ${rel.format(Math.ceil(left / 60_000), "minute")}`;
}

export function daysLabel(days: number, locale: Locale = "fr"): string {
  if (locale === "en") return days === 1 ? "1 day" : `${days} days`;
  return days === 1 ? "1 jour" : `${days} jours`;
}

export function entryCountText(count: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (count === 0) return "No saved dictations.";
    return count === 1 ? "1 saved dictation." : `${FORMATTERS.en.number.format(count)} saved dictations.`;
  }
  if (count === 0) return "Aucune dictée enregistrée.";
  return count === 1 ? "1 dictée enregistrée." : `${count} dictées enregistrées.`;
}

export function resultCountText(count: number, more: boolean, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (count === 0) return "No matching dictations.";
    const base = count === 1 ? "1 dictation found" : `${FORMATTERS.en.number.format(count)} dictations found`;
    return more ? `${base}, more can be loaded.` : `${base}.`;
  }
  if (count === 0) return "Aucune dictée trouvée.";
  const base = count === 1 ? "1 dictée trouvée" : `${count} dictées trouvées`;
  return more ? `${base}, d’autres peuvent être affichées.` : `${base}.`;
}
