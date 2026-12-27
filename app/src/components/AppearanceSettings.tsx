// The appearance, in Réglages > Apparence and in the prise en main: the theme
// (cards with a small preview drawn from the theme's manifest or its palette),
// its colours (PaletteEditor) and the scheme (Système, Clair, Sombre). Native
// radio groups: arrow keys move between options. Changes apply at once.

import { useId, type CSSProperties } from "react";
import { fmt, useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { settingSaveErrorText } from "../labels/fr";
import { resolveScheme, type Appearance, type Scheme } from "../themes/appearance";
import { useAppearance } from "../themes/AppearanceProvider";
import { mix } from "../themes/palette/color";
import { deriveTheme } from "../themes/palette/derive";
import type { ThemePalette } from "../themes/palette/palette";
import { THEME_IDS, THEMES, themeCopy, type ThemeId, type ThemeManifest } from "../themes/registry";
import { Card, ChoiceGroup, FieldError } from "./controls";
import { Glyph } from "./Icon";
import { PaletteEditor } from "./PaletteEditor";
import "./AppearanceSettings.css";

/** Where each ambient colour of a preview glows from. */
const GLOW_SPOTS = ["8% 100%", "58% 112%", "100% 0%", "26% -8%"];

export function AppearanceSettings({ id }: { id: string }) {
  const m = useMessages(COMMON).appearance;
  return (
    <Card id={id} title={m.title} description={m.description}>
      <AppearanceControls />
    </Card>
  );
}

/** Theme, colours and mode, without their frame. */
export function AppearanceControls() {
  const locale = useLocale();
  const m = useMessages(COMMON).appearance;
  const { appearance, scheme, palette, error, setAppearance } = useAppearance();
  const schemes = [
    { value: "system" as const, label: m.schemeSystem },
    { value: "light" as const, label: m.schemeLight },
    { value: "dark" as const, label: m.schemeDark },
  ];
  const schemeWord = scheme === "dark" ? m.schemeWordDark : m.schemeWordLight;
  return (
    <>
      <ThemePicker appearance={appearance} onChange={(theme) => void setAppearance({ theme })} />
      <PaletteEditor />
      <ChoiceGroup
        legend={m.modeLegend}
        name="colorScheme"
        variant="segmented"
        value={palette ? scheme : appearance.colorScheme}
        disabled={palette !== null}
        options={schemes}
        description={
          palette
            ? fmt(m.modeFromPalette, { scheme: schemeWord })
            : appearance.colorScheme === "system"
            ? fmt(m.modeFromSystem, { scheme: schemeWord })
            : undefined
        }
        onChange={(colorScheme) => void setAppearance({ colorScheme })}
      />
      {error ? <FieldError>{settingSaveErrorText(error, locale)}</FieldError> : null}
    </>
  );
}

function ThemePicker({
  appearance,
  onChange,
}: {
  appearance: Appearance;
  onChange: (theme: ThemeId) => void;
}) {
  const locale = useLocale();
  const m = useMessages(COMMON).appearance;
  const id = useId();
  return (
    <fieldset className="choices theme-picker">
      <legend className="choices__legend">{m.themeLegend}</legend>
      <div className="theme-picker__options">
        {THEME_IDS.map((themeId) => {
          const theme = THEMES[themeId];
          const copy = themeCopy(themeId, locale);
          const optionId = `${id}-${themeId}`;
          return (
            <label key={themeId} className="theme-option" htmlFor={optionId}>
              <input
                id={optionId}
                className="theme-option__input"
                type="radio"
                name="theme"
                value={themeId}
                checked={appearance.theme === themeId}
                aria-labelledby={`${optionId}-label`}
                aria-describedby={`${optionId}-desc`}
                onChange={() => onChange(themeId)}
              />
              <span className="theme-option__body">
                <ThemePreview
                  theme={theme}
                  scheme={resolveScheme(appearance.colorScheme)}
                  palette={appearance.palettes?.[themeId]}
                />
                <span className="theme-option__text">
                  <span id={`${optionId}-label`} className="theme-option__label">
                    {copy.label}
                  </span>
                  <span id={`${optionId}-desc`} className="theme-option__desc">
                    {copy.description}
                  </span>
                </span>
                <span className="theme-option__check" aria-hidden="true">
                  <Glyph name="check" />
                </span>
              </span>
            </label>
          );
        })}
      </div>
    </fieldset>
  );
}

/**
 * A tiny window in the colours the theme would wear (its palette, or its
 * manifest's, whatever the active theme): rail, sheet, a title, two lines and a button, over the
 * theme's ambient glow if it has one. A theme may reshape its own preview in
 * `themes/<id>/preview.css`, keyed on `data-preview`. Decorative.
 */
function ThemePreview({
  theme,
  scheme,
  palette,
}: {
  theme: ThemeManifest;
  scheme: Scheme;
  palette?: ThemePalette;
}) {
  const colors: readonly string[] = palette ? deriveTheme(theme.id, palette).swatches : theme.swatches[scheme];
  const [background, surface = background, text = surface, accent = text, extra = accent] = colors;
  const glow = palette
    ? palette.glow
      ? [mix(background, accent, 0.6), mix(background, accent, 0.4), mix(background, extra, 0.6)]
      : []
    : (theme.glow?.[scheme] ?? []);
  const style = {
    "--preview-bg": background,
    "--preview-surface": surface,
    "--preview-text": text,
    "--preview-accent": accent,
    "--preview-extra": extra,
    backgroundImage: glow.length
      ? glow
          .map((color, index) => `radial-gradient(70% 90% at ${GLOW_SPOTS[index % GLOW_SPOTS.length]}, ${color}, transparent)`)
          .join(", ")
      : undefined,
  } as CSSProperties;
  return (
    <span
      className="theme-preview"
      style={style}
      data-preview={theme.id}
      data-glass={theme.glow ? "" : undefined}
      aria-hidden="true"
    >
      <span className="theme-preview__window">
        <span className="theme-preview__rail">
          <i />
          <i />
          <i />
        </span>
        <span className="theme-preview__sheet">
          <i className="theme-preview__title" />
          <i className="theme-preview__line" />
          <i className="theme-preview__line theme-preview__line--short" />
          <i className="theme-preview__button" />
        </span>
      </span>
      <span className="theme-preview__swatches">
        {colors.map((color, index) => (
          <i key={`${color}-${index}`} style={{ background: color }} />
        ))}
      </span>
    </span>
  );
}
