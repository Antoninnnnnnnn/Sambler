// Localized wording of the Activity screen: dates, durations, counts. Inputs
// are counters and local dates only.

import type { Locale } from "../../i18n";
import { formatCount } from "../../labels/fr";
import { addDays, type SavedTime } from "./model";

const FORMATTERS = {
  fr: {
    monthLong: new Intl.DateTimeFormat("fr-FR", { month: "long" }),
    monthShort: new Intl.DateTimeFormat("fr-FR", { month: "short" }),
    weekdayLong: new Intl.DateTimeFormat("fr-FR", { weekday: "long" }),
    weekdayShort: new Intl.DateTimeFormat("fr-FR", { weekday: "short" }),
  },
  en: {
    monthLong: new Intl.DateTimeFormat("en-US", { month: "long" }),
    monthShort: new Intl.DateTimeFormat("en-US", { month: "short" }),
    weekdayLong: new Intl.DateTimeFormat("en-US", { weekday: "long" }),
    weekdayShort: new Intl.DateTimeFormat("en-US", { weekday: "short" }),
  },
} as const;

/** « 1er juillet », « 24 août », « 3 janvier 2026 » / « July 1 », « August 24 », « January 3, 2026 ». */
export function formatDay(date: Date, reference: Date = new Date(), locale: Locale = "fr"): string {
  const sameYear = date.getFullYear() === reference.getFullYear();
  if (locale === "en") {
    const base = `${FORMATTERS.en.monthLong.format(date)} ${date.getDate()}`;
    return sameYear ? base : `${base}, ${date.getFullYear()}`;
  }
  const day = date.getDate() === 1 ? "1er" : String(date.getDate());
  const year = sameYear ? "" : ` ${date.getFullYear()}`;
  return `${day} ${FORMATTERS.fr.monthLong.format(date)}${year}`;
}

/** « vendredi 20 novembre » / « Friday, November 20 ». */
export function formatWeekday(date: Date, reference: Date = new Date(), locale: Locale = "fr"): string {
  if (locale === "en") {
    return `${FORMATTERS.en.weekdayLong.format(date)}, ${formatDay(date, reference, locale)}`;
  }
  return `${FORMATTERS.fr.weekdayLong.format(date)} ${formatDay(date, reference, locale)}`;
}

/** « ven. », « sam. » / « Fri », « Sat ». */
export function shortWeekday(date: Date, locale: Locale = "fr"): string {
  return FORMATTERS[locale].weekdayShort.format(date);
}

/** « sam. 21 nov. » / « Sat, Nov 21 ». */
export function shortDay(date: Date, locale: Locale = "fr"): string {
  const f = FORMATTERS[locale];
  if (locale === "en") {
    return `${f.weekdayShort.format(date)}, ${f.monthShort.format(date)} ${date.getDate()}`;
  }
  return `${f.weekdayShort.format(date)} ${date.getDate() === 1 ? "1er" : date.getDate()} ${f.monthShort.format(date)}`;
}

/** « août », « sept. » / « Aug », « Sep ». */
export function shortMonth(date: Date, locale: Locale = "fr"): string {
  return FORMATTERS[locale].monthShort.format(date);
}

/** « aujourd’hui », « hier » or « vendredi 20 novembre » / « today », « yesterday » or « Friday, November 20 ». */
export function relativeDay(date: Date, today: Date, locale: Locale = "fr"): string {
  if (date.getTime() === today.getTime()) return locale === "en" ? "today" : "aujourd’hui";
  if (date.getTime() === addDays(today, -1).getTime()) return locale === "en" ? "yesterday" : "hier";
  return formatWeekday(date, today, locale);
}

/**
 * A large figure, « 48 312 » (fr) or « 48,312 » (en): in French, a no-break
 * space as the thousands separator, since the narrow one nearly vanishes in
 * the display face and in small chart labels. Tables keep `formatCount`:
 * their tabular figures align.
 */
export function formatFigure(value: number, locale: Locale = "fr"): string {
  if (locale === "en") return formatCount(value, locale);
  return formatCount(value, locale).replace(/ /g, " ");
}

/** « 0 mot », « 1 mot », « 1 284 mots » / « 0 words », « 1 word », « 1,284 words ». */
export function wordsText(value: number, locale: Locale = "fr"): string {
  if (locale === "en") return `${formatFigure(value, locale)} ${value === 1 ? "word" : "words"}`;
  return `${formatFigure(value, locale)} ${value < 2 ? "mot" : "mots"}`;
}

/** « 1 jour », « 31 jours » / « 0 days », « 1 day », « 31 days ». */
export function daysText(value: number, locale: Locale = "fr"): string {
  if (locale === "en") return `${formatCount(value, locale)} ${value === 1 ? "day" : "days"}`;
  return `${formatCount(value, locale)} ${value < 2 ? "jour" : "jours"}`;
}

/** « du 24 août au 23 septembre », or « le 24 août » / « from August 24 to September 23 », or « on August 24 ». */
export function rangeText(from: Date, to: Date, reference: Date = new Date(), locale: Locale = "fr"): string {
  if (locale === "en") {
    if (from.getTime() === to.getTime()) return `on ${formatDay(from, reference, locale)}`;
    return `from ${formatDay(from, reference, locale)} to ${formatDay(to, reference, locale)}`;
  }
  if (from.getTime() === to.getTime()) return `le ${formatDay(from, reference, locale)}`;
  return `du ${formatDay(from, reference, locale)} au ${formatDay(to, reference, locale)}`;
}

export interface Duration {
  hours: number;
  minutes: number;
}

export function splitMinutes(total: number): Duration {
  const minutes = Math.max(0, Math.floor(total));
  return { hours: Math.floor(minutes / 60), minutes: minutes % 60 };
}

/** « 15 h 42 », « 42 min », « 0 min » / « 15h 42m », « 42 min », « 0 min ». */
export function formatDuration(total: number, locale: Locale = "fr"): string {
  const { hours, minutes } = splitMinutes(total);
  if (hours === 0) return `${minutes} min`;
  if (locale === "en") return `${formatCount(hours, locale)}h ${String(minutes).padStart(2, "0")}m`;
  return `${formatCount(hours, locale)} h ${String(minutes).padStart(2, "0")}`;
}

/** « 15 heures et 42 minutes » / « 15 hours and 42 minutes », for screen readers. */
export function spokenDuration(total: number, locale: Locale = "fr"): string {
  const { hours, minutes } = splitMinutes(total);
  if (locale === "en") {
    const minutesText = `${minutes} ${minutes === 1 ? "minute" : "minutes"}`;
    if (hours === 0) return minutesText;
    const hoursText = `${formatCount(hours, locale)} ${hours === 1 ? "hour" : "hours"}`;
    return minutes === 0 ? hoursText : `${hoursText} and ${minutesText}`;
  }
  const minutesText = `${minutes} ${minutes < 2 ? "minute" : "minutes"}`;
  if (hours === 0) return minutesText;
  const hoursText = `${formatCount(hours, locale)} ${hours < 2 ? "heure" : "heures"}`;
  return minutes === 0 ? hoursText : `${hoursText} et ${minutesText}`;
}

/** The sentence under the figures: how the time saved is computed, with its numbers. */
export function savedExplanation(words: number, saved: SavedTime, locale: Locale = "fr"): string {
  if (locale === "en") {
    const speaking = saved.estimated
      ? `minus about ${formatDuration(saved.speakingMinutes, locale)} of speaking, based on your average speed`
      : `minus ${formatDuration(saved.speakingMinutes, locale)} of actual speaking`;
    return (
      `Time saved: ${wordsText(words, locale)} ÷ 40 words/min, i.e. ${formatDuration(saved.typingMinutes, locale)} of typing, ` +
      `${speaking}.`
    );
  }
  const speaking = saved.estimated
    ? `moins environ ${formatDuration(saved.speakingMinutes, locale)} de parole, d’après votre vitesse moyenne`
    : `moins ${formatDuration(saved.speakingMinutes, locale)} de parole réelle`;
  return (
    `Temps gagné : ${wordsText(words, locale)} ÷ 40 mots/min, soit ${formatDuration(saved.typingMinutes, locale)} de frappe au clavier, ` +
    `${speaking}.`
  );
}
