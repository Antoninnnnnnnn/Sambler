// Localized copy and formatters for the Carnet. Inputs are dates, counts,
// statuses and file names: never the text of a note.

import type { Locale } from "../../i18n";
import type { CommandError, FileTranscription, PlatformOs } from "../../ipc/contract";
import { commandErrorText, formatCount, wordsUnit } from "../../labels/fr";
import { wordCount } from "../../labels/history";

/** What the native side reads (transcribe/decode.rs), as shown to the person. */
export const AUDIO_FORMATS = "WAV, Ogg Opus, MP3, M4A/AAC, WMA et FLAC";
export const AUDIO_FORMATS_LINUX = "WAV, Ogg Opus, MP3, M4A/AAC et FLAC";
export const AUDIO_LIMITS = "jusqu’à 2 heures et 2 Go";

export function audioFormats(locale: Locale = "fr", os: PlatformOs = "windows"): string {
  if (os === "linux" || os === "macos") {
    return locale === "en" ? "WAV, Ogg Opus, MP3, M4A/AAC, and FLAC" : AUDIO_FORMATS_LINUX;
  }
  return locale === "en" ? "WAV, Ogg Opus, MP3, M4A/AAC, WMA, and FLAC" : AUDIO_FORMATS;
}

export function audioLimits(locale: Locale = "fr"): string {
  return locale === "en" ? "up to 2 hours and 2 GB" : AUDIO_LIMITS;
}

export const UNSUPPORTED_NOTES = "Le Carnet n’est pas disponible dans cette version de Sambler.";
export const UNSUPPORTED_TRANSCRIPTION = "La transcription de fichiers n’est pas disponible dans cette version de Sambler.";

export function unsupportedNotesText(locale: Locale = "fr"): string {
  return locale === "en" ? "Notebook is not available in this version of Sambler." : UNSUPPORTED_NOTES;
}

export function unsupportedTranscriptionText(locale: Locale = "fr"): string {
  return locale === "en"
    ? "Audio file transcription is not available in this version of Sambler."
    : UNSUPPORTED_TRANSCRIPTION;
}

/** The native marker of a passage Rambler could not transcribe. */
export const UNTRANSCRIBED_MARK = "[Passage non transcrit]";
export const UNTRANSCRIBED_MARK_EN = "[Untranscribed segment]";

export function untranscribedMark(locale: Locale = "fr"): string {
  return locale === "en" ? UNTRANSCRIBED_MARK_EN : UNTRANSCRIBED_MARK;
}

/**
 * A command this native side does not know (an older Sambler): Tauri rejects
 * with a plain string, which `toCommandError` turns into the `unknown` code.
 */
export function isUnsupported(error: CommandError): boolean {
  return error.code === "unknown";
}

export function transcriptionErrorText(error: CommandError, locale: Locale = "fr"): string {
  return isUnsupported(error) ? unsupportedTranscriptionText(locale) : commandErrorText(error, undefined, locale);
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

const FORMATTERS = {
  fr: {
    clock: new Intl.DateTimeFormat("fr-FR", { hour: "2-digit", minute: "2-digit" }),
    weekday: new Intl.DateTimeFormat("fr-FR", { weekday: "long" }),
    dayMonth: new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short" }),
    dayMonthYear: new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short", year: "numeric" }),
    fullDate: new Intl.DateTimeFormat("fr-FR", { dateStyle: "long", timeStyle: "short" }),
  },
  en: {
    clock: new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" }),
    weekday: new Intl.DateTimeFormat("en-US", { weekday: "long" }),
    dayMonth: new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" }),
    dayMonthYear: new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", year: "numeric" }),
    fullDate: new Intl.DateTimeFormat("en-US", { dateStyle: "long", timeStyle: "short" }),
  },
} as const;

function startOfDay(ms: number): number {
  const date = new Date(ms);
  date.setHours(0, 0, 0, 0);
  return date.getTime();
}

function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** « À l’instant », « Il y a 5 min », « Il y a 3 h », « Hier, 14:02 », « Mardi », « 12 nov. », « 12 nov. 2024 ». */
export function relativeDate(ms: number, now = Date.now(), locale: Locale = "fr"): string {
  const age = now - ms;
  const f = FORMATTERS[locale];
  if (locale === "en") {
    if (age < MINUTE) return "Just now";
    if (age < HOUR) return `${Math.floor(age / MINUTE)} min ago`;
    const days = Math.round((startOfDay(now) - startOfDay(ms)) / DAY);
    if (days <= 0) return `${Math.floor(age / HOUR)} hr ago`;
    if (days === 1) return `Yesterday, ${f.clock.format(ms)}`;
    if (days < 7) return capitalize(f.weekday.format(ms));
    return new Date(ms).getFullYear() === new Date(now).getFullYear() ? f.dayMonth.format(ms) : f.dayMonthYear.format(ms);
  }
  if (age < MINUTE) return "À l’instant";
  if (age < HOUR) return `Il y a ${Math.floor(age / MINUTE)} min`;
  const days = Math.round((startOfDay(now) - startOfDay(ms)) / DAY);
  if (days <= 0) return `Il y a ${Math.floor(age / HOUR)} h`;
  if (days === 1) return `Hier, ${f.clock.format(ms)}`;
  if (days < 7) return capitalize(f.weekday.format(ms));
  return new Date(ms).getFullYear() === new Date(now).getFullYear() ? f.dayMonth.format(ms) : f.dayMonthYear.format(ms);
}

/** « Modifiée à l’instant », « Modifiée il y a 5 min », « Modifiée hier à 14:02 », « Modifiée le 12 nov. ». */
export function editedText(ms: number, now = Date.now(), locale: Locale = "fr"): string {
  const age = now - ms;
  const f = FORMATTERS[locale];
  if (locale === "en") {
    if (age < MINUTE) return "Edited just now";
    if (age < HOUR) return `Edited ${Math.floor(age / MINUTE)} min ago`;
    const days = Math.round((startOfDay(now) - startOfDay(ms)) / DAY);
    if (days <= 0) return `Edited ${Math.floor(age / HOUR)} hr ago`;
    if (days === 1) return `Edited yesterday at ${f.clock.format(ms)}`;
    if (days < 7) return `Edited ${f.weekday.format(ms)}`;
    const date = new Date(ms).getFullYear() === new Date(now).getFullYear() ? f.dayMonth.format(ms) : f.dayMonthYear.format(ms);
    return `Edited ${date}`;
  }
  if (age < MINUTE) return "Modifiée à l’instant";
  if (age < HOUR) return `Modifiée il y a ${Math.floor(age / MINUTE)} min`;
  const days = Math.round((startOfDay(now) - startOfDay(ms)) / DAY);
  if (days <= 0) return `Modifiée il y a ${Math.floor(age / HOUR)} h`;
  if (days === 1) return `Modifiée hier à ${f.clock.format(ms)}`;
  if (days < 7) return `Modifiée ${f.weekday.format(ms)}`;
  const date = new Date(ms).getFullYear() === new Date(now).getFullYear() ? f.dayMonth.format(ms) : f.dayMonthYear.format(ms);
  return `Modifiée le ${date}`;
}

/** « 21 novembre 2026 à 14:02 », for a tooltip. */
export function longDate(ms: number, locale: Locale = "fr"): string {
  return FORMATTERS[locale].fullDate.format(ms);
}

export function wordsText(count: number, locale: Locale = "fr"): string {
  return `${formatCount(count, locale)} ${wordsUnit(count, locale)}`;
}

export function notesCountText(count: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (count === 0) return "No notes";
    return count === 1 ? "1 note" : `${formatCount(count, locale)} notes`;
  }
  if (count === 0) return "Aucune note";
  return count === 1 ? "1 note" : `${formatCount(count, locale)} notes`;
}

/** Spoken after a search (a count only, never the query). */
export function searchResultText(count: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (count === 0) return "No matching notes.";
    return count === 1 ? "1 matching note." : `${formatCount(count, locale)} matching notes.`;
  }
  if (count === 0) return "Aucune note ne correspond.";
  return count === 1 ? "1 note correspond." : `${formatCount(count, locale)} notes correspondent.`;
}

/** Lowercase and without accents, for a forgiving title search. */
export function searchKey(text: string): string {
  return text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
}

/** « 42 s », « 7 min 42 s », « 1 h 05 min » / « 42s », « 7m 42s », « 1h 05m ». */
export function formatDuration(ms: number, locale: Locale = "fr"): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (locale === "en") {
    if (hours > 0) return `${hours}h ${String(minutes).padStart(2, "0")}m`;
    if (minutes > 0) return seconds > 0 ? `${minutes}m ${String(seconds).padStart(2, "0")}s` : `${minutes} min`;
    return `${seconds}s`;
  }
  if (hours > 0) return `${hours} h ${String(minutes).padStart(2, "0")} min`;
  if (minutes > 0) return seconds > 0 ? `${minutes} min ${String(seconds).padStart(2, "0")} s` : `${minutes} min`;
  return `${seconds} s`;
}

/** « 45 % » (French no-break space) / « 45% ». */
export function percentText(progress: number, locale: Locale = "fr"): string {
  const value = Math.round(Math.min(1, Math.max(0, progress)) * 100);
  return locale === "en" ? `${value}%` : `${value} %`;
}

/** Remaining time, once enough audio went through to estimate it. */
export function remainingText(job: FileTranscription, now = Date.now(), locale: Locale = "fr"): string | null {
  if (job.status !== "running" || job.progress < 0.08 || job.progress >= 1) return null;
  const elapsed = now - job.startedAt;
  if (elapsed < 5000) return null;
  const left = (elapsed * (1 - job.progress)) / job.progress;
  if (locale === "en") {
    if (left < MINUTE) return "Less than a minute left";
    const minutes = Math.round(left / MINUTE);
    return minutes === 1 ? "About 1 minute left" : `About ${minutes} minutes left`;
  }
  if (left < MINUTE) return "Moins d’une minute restante";
  const minutes = Math.round(left / MINUTE);
  return minutes === 1 ? "Environ 1 minute restante" : `Environ ${minutes} minutes restantes`;
}

/** « Transcription · réunion.m4a » notes, made by the native transcription. */
export function isTranscriptionTitle(title: string): boolean {
  return title.startsWith("Transcription · ");
}

/** First non-empty line, at most 80 characters (like the native title). */
export function titleOf(text: string): string {
  const line = text.split("\n").find((each) => each.trim()) ?? "";
  return line.trim().slice(0, 80);
}

export function countWords(text: string): number {
  return wordCount(text);
}

/** The base name of a dropped or chosen path (the full path is never shown). */
export function baseName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** Spoken when a transcription ends (no file name, no text). */
export function transcriptionEndAnnouncement(job: FileTranscription, locale: Locale = "fr"): string | null {
  if (locale === "en") {
    switch (job.status) {
      case "done":
        return `Transcription complete: ${wordsText(job.words, locale)}, saved in a new Notebook note.`;
      case "failed":
        return job.noteId
          ? "Transcription stopped early. A partial note is in Notebook."
          : "Transcription failed.";
      case "cancelled":
        return "Transcription cancelled.";
      case "running":
        return null;
    }
  }
  switch (job.status) {
    case "done":
      return `Transcription terminée : ${wordsText(job.words, locale)}, enregistrés dans une nouvelle note du Carnet.`;
    case "failed":
      return job.noteId
        ? "La transcription s’est arrêtée avant la fin. Une note partielle est dans le Carnet."
        : "La transcription a échoué.";
    case "cancelled":
      return "Transcription annulée.";
    case "running":
      return null;
  }
}
