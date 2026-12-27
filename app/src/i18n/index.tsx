import { createContext, useContext, useEffect, useMemo, type ReactNode } from "react";
import { applyDocumentLocale, formatTemplate, resolveUiLanguage, type Locale, type UiLanguage } from "./locale";

export { applyDocumentLocale, detectBrowserLocale, formatTemplate, isLocale, isUiLanguage, resolveUiLanguage, SUPPORTED_LOCALES } from "./locale";
export type { Locale, UiLanguage } from "./locale";

/** Recursive structural type ensuring EN dictionaries have every key of FR. */
export type DeepStringRecord<T> = {
  readonly [K in keyof T]: T[K] extends string ? string : DeepStringRecord<T[K]>;
};

export interface I18nContextValue {
  locale: Locale;
}

const I18nContext = createContext<I18nContextValue>({ locale: "fr" });

export function I18nProvider({
  locale,
  children,
}: {
  locale: Locale;
  children: ReactNode;
}) {
  useEffect(() => {
    applyDocumentLocale(locale);
  }, [locale]);

  const value = useMemo<I18nContextValue>(() => ({ locale }), [locale]);
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

/** Active resolved interface locale ("fr" or "en"). Defaults to "fr" outside provider. */
export function useLocale(): Locale {
  return useContext(I18nContext).locale;
}

/** Pick the active dictionary from a `{ fr, en }` pair. */
export function useMessages<T>(pair: { readonly fr: T; readonly en: T }): T {
  const locale = useLocale();
  return pair[locale];
}

/** Resolve UI locale from settings + UiState (used by AppProviders). */
export function selectActiveLocale(
  settingsUiLanguage: UiLanguage | undefined,
  stateUiLanguage: Locale | undefined,
): Locale {
  return resolveUiLanguage(settingsUiLanguage, stateUiLanguage, "fr");
}

export { formatTemplate as fmt };
