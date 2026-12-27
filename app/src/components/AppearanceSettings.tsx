// The appearance, in Réglages > Apparence and in the prise en main: the theme
// (cards with a small preview drawn from the theme's manifest or its palette),
// its colours (PaletteEditor) and the scheme (Système, Clair, Sombre). Native
// radio groups: arrow keys move between options. Changes apply at once.

import { useId, type CSSProperties } from "react";
import { settingSaveErrorText } from "../labels/fr";
import { resolveScheme, type Appearance, type Scheme } from "../themes/appearance";
import { useAppearance } from "../themes/AppearanceProvider";
import { mix } from "../themes/palette/color";
import { deriveTheme } from "../themes/palette/derive";
import type { ThemePalette } from "../themes/palette/palette";
import { THEME_IDS, THEMES, type ThemeId, type ThemeManifest } from "../themes/registry";
import { Card, ChoiceGroup, FieldError } from "./controls";
import { Glyph } from "./Icon";
import { PaletteEditor } from "./PaletteEditor";
import "./AppearanceSettings.css";

const SCHEMES = [
  { value: "system", label: "Système" },
  { value: "light", label: "Clair" },
  { value: "dark", label: "Sombre" },
] as const;

/** Where each ambient colour of a preview glows from. */
const GLOW_SPOTS = ["8% 100%", "58% 112%", "100% 0%", "26% -8%"];

export function AppearanceSettings({ id }: { id: string }) {
  return (
    <Card id={id} title="Apparence" description="Le thème et les couleurs s’appliquent tout de suite, à toute l’application.">
      <AppearanceControls />
    </Card>
  );
}

/** Theme, colours and mode, without their frame. */
export function AppearanceControls() {
  const { appearance, scheme, palette, error, setAppearance } = useAppearance();
  return (
    <>
      <ThemePicker appearance={appearance} onChange={(theme) => void setAppearance({ theme })} />
      <PaletteEditor />
      <ChoiceGroup
        legend="Mode"
        name="colorScheme"
        variant="segmented"
        value={palette ? scheme : appearance.colorScheme}
        disabled={palette !== null}
        options={SCHEMES.map((option) => ({ ...option }))}
        description={
          palette
            ? `Suit votre couleur de fond : ${scheme === "dark" ? "sombre" : "clair"}. Avec les couleurs d’origine, vous choisissez le mode.`
            : appearance.colorScheme === "system"
            ? `Suit le mode de votre ordinateur : ${scheme === "dark" ? "sombre" : "clair"} en ce moment.`
            : undefined
        }
        onChange={(colorScheme) => void setAppearance({ colorScheme })}
      />
      {error ? <FieldError>{settingSaveErrorText(error)}</FieldError> : null}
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
  const id = useId();
  return (
    <fieldset className="choices theme-picker">
      <legend className="choices__legend">Thème</legend>
      <div className="theme-picker__options">
        {THEME_IDS.map((themeId) => {
          const theme = THEMES[themeId];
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
                    {theme.label}
                  </span>
                  <span id={`${optionId}-desc`} className="theme-option__desc">
                    {theme.description}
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
