// Pure helpers that put a dictated result into a note at the cursor. They
// handle text but never log, announce or store it.

import type { Locale } from "../../i18n";
import type { DraftView } from "../../ipc/contract";
import { untranscribedMark } from "./labels";

export interface DictatedText {
  text: string;
  /** Some passages could not be recovered and are marked in the text. */
  gaps: boolean;
}

/**
 * The text of a recent result: the rendered full text when complete,
 * otherwise the parts that arrived, with the native marker where a passage
 * is missing or was refused.
 */
export function dictatedText(view: DraftView, locale: Locale = "fr"): DictatedText {
  if (view.fullText !== null) return { text: view.fullText, gaps: false };
  let gaps = false;
  const mark = untranscribedMark(locale);
  const pieces = view.parts.flatMap((part) => {
    if (part.text !== null && (part.status === "admitted" || part.status === "needs-review")) return [part.text];
    if (part.status === "no-text") return [];
    gaps = true;
    return [mark];
  });
  return { text: pieces.join(" "), gaps };
}

/**
 * Plain-text tidying: Rambler formats some enumerations as Markdown bullets
 * ("\n\n*   élément"); a note shows them as « • élément ». Trailing spaces and
 * runs of blank lines go; leading line breaks are kept for the caller.
 */
export function tidyDictation(raw: string): string {
  return raw
    .replace(/\r\n?/g, "\n")
    .replace(/^[ \t]*[*•][ \t]+/gm, "• ")
    .replace(/[ \t]+$/gm, "")
    .replace(/\n{3,}/g, "\n\n")
    .replace(/\s+$/, "");
}

export interface Insertion {
  text: string;
  /** Caret position right after the inserted text. */
  caret: number;
}

/** Punctuation and whitespace that never take a preceding space (Latin, CJK, Arabic/Urdu, Devanagari). */
const NO_SPACE_BEFORE = /^[\s.,;:!?…)\]}»”’。、，；：！？）】》」』،؛؟۔।॥]/;
/** Opening brackets/quotes that never take a trailing space before inserted text. */
const NO_SPACE_AFTER = /[\s([{"'«“‘（【《「『]$/;
/** Scripts that do not separate words with ASCII spaces (CJK + Thai). */
const NO_INTERWORD_SPACE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]/u;

function lastChar(text: string): string {
  const chars = Array.from(text);
  return chars[chars.length - 1] ?? "";
}

function firstChar(text: string): string {
  return Array.from(text)[0] ?? "";
}

function needsSpaceBetween(left: string, right: string): boolean {
  if (!left || !right) return false;
  if (NO_SPACE_AFTER.test(left) || NO_SPACE_BEFORE.test(right)) return false;
  if (NO_INTERWORD_SPACE.test(lastChar(left)) && NO_INTERWORD_SPACE.test(firstChar(right))) return false;
  return true;
}

/**
 * Insert `raw` in `value` in place of the selection [start, end), with the
 * spaces a person would type: none at the start of a line, one between words
 * (none between CJK/Thai characters or before punctuation). A result that opens
 * with line breaks (a list after a sentence) keeps them.
 */
export function insertAtSelection(value: string, start: number, end: number, raw: string): Insertion {
  const from = Math.max(0, Math.min(start, value.length));
  const to = Math.max(from, Math.min(end, value.length));
  const before = value.slice(0, from);
  const after = value.slice(to);
  let piece = tidyDictation(raw);
  if (!piece.trim()) return { text: value, caret: from };

  const lead = /^\s*/.exec(piece)?.[0] ?? "";
  const body = piece.slice(lead.length);
  if (before === "" || before.endsWith("\n")) {
    piece = body;
  } else if (lead.includes("\n")) {
    piece = lead.replace(/[^\n]/g, "") + body;
  } else {
    piece = (needsSpaceBetween(before, body) ? " " : "") + body;
  }
  if (after !== "" && needsSpaceBetween(piece, after)) piece += " ";
  return { text: before + piece + after, caret: before.length + piece.length };
}
