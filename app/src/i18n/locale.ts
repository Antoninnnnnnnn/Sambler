// Locale types and resolution helpers shared by React UI, pure label modules
// and the standalone floating overlay.

import type { ResolvedLocale, UiLanguage } from "../ipc/contract";

export type Locale = ResolvedLocale;
export type { UiLanguage };

export const SUPPORTED_LOCALES: readonly Locale[] = ["fr", "en"] as const;

export function isLocale(value: unknown): value is Locale {
  return value === "fr" || value === "en";
}

export function isUiLanguage(value: unknown): value is UiLanguage {
  return value === "system" || value === "fr" || value === "en";
}

/** Detect French vs English from the browser/WebView language. */
export function detectBrowserLocale(fallback: Locale = "fr"): Locale {
  if (typeof navigator === "undefined") return fallback;
  const raw = navigator.language || navigator.languages?.[0] || "";
  if (!raw) return fallback;
  return raw.toLowerCase().startsWith("fr") ? "fr" : "en";
}

/** Resolve a stored `UiLanguage` choice to a concrete `"fr" | "en"` locale. */
export function resolveUiLanguage(
  choice: UiLanguage | undefined,
  stateLocale?: Locale,
  fallback: Locale = "fr",
): Locale {
  if (choice === "fr" || choice === "en") return choice;
  if (stateLocale === "fr" || stateLocale === "en") return stateLocale;
  return fallback;
}

/** Keep `<html lang="...">` synchronized with the active interface language. */
export function applyDocumentLocale(locale: Locale, doc: Document = document): void {
  if (doc.documentElement.lang !== locale) {
    doc.documentElement.lang = locale;
  }
}

/**
 * Replace `{name}` placeholders in a translated template string.
 * Leaves unknown placeholders untouched so tests can detect mismatches.
 */
export function formatTemplate(template: string, vars: Record<string, string | number>): string {
  return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (match, key: string) =>
    key in vars ? String(vars[key]) : match,
  );
}
