// The colours of the active theme: ready-made palettes and the person's own
// (one radio group), then a colour wheel for each of the theme's three
// colours. Everything applies while the hand moves; the provider saves once it
// rests. The rest of the theme follows from these three (themes/palette).

import { useEffect, useId, useRef, useState, type CSSProperties, type FormEvent } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { fmt, useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { resolveScheme } from "../themes/appearance";
import { useAppearance } from "../themes/AppearanceProvider";
import { hexToHsl, hslToHex, parseHex, type Hsl } from "../themes/palette/color";
import { deriveTheme } from "../themes/palette/derive";
import {
  colorsOf,
  MAX_PALETTE_NAME,
  MAX_SAVED_PALETTES,
  originalPalette,
  PALETTE_ROLES,
  samePalette,
  type PaletteRole,
  type ThemePalette,
} from "../themes/palette/palette";
import { PALETTE_PRESETS, palettePresetName } from "../themes/palette/presets";
import { themeCopy } from "../themes/registry";
import { ColorWheel } from "./ColorWheel";
import { Switch } from "./controls";
import { Glyph } from "./Icon";
import "./PaletteEditor.css";

const ORIGINAL = "original";
const CUSTOM = "custom";

interface PaletteOption {
  id: string;
  name: string;
  colors: ThemePalette;
  saved?: boolean;
}

export function PaletteEditor() {
  const locale = useLocale();
  const m = useMessages(COMMON).palette;
  const { appearance, manifest, palette, setPalette, savedPalettes, canSavePalette, savePalette, deletePalette } =
    useAppearance();
  const announce = useAnnounce();
  const id = useId();
  const theme = appearance.theme;
  const original = originalPalette(theme, resolveScheme(appearance.colorScheme));
  const colors = palette ?? original;

  const options: PaletteOption[] = [
    { id: ORIGINAL, name: m.original, colors: original },
    ...PALETTE_PRESETS[theme].map((preset) => ({
      id: preset.id,
      name: palettePresetName(preset, locale),
      colors: colorsOf(preset),
    })),
    ...savedPalettes.map((saved) => ({ id: saved.id, name: saved.name, colors: colorsOf(saved), saved: true })),
  ];
  const selected = palette
    ? // The person's own first: it may have the colours of a ready-made one.
      ([...options].reverse().find((option) => option.id !== ORIGINAL && samePalette(option.colors, palette))?.id ??
      CUSTOM)
    : ORIGINAL;
  if (selected === CUSTOM) options.push({ id: CUSTOM, name: m.custom, colors });

  const pendingFocus = useRef<string | null>(null);
  useEffect(() => {
    const target = pendingFocus.current;
    if (!target) return;
    pendingFocus.current = null;
    const next = document.getElementById(`${id}-${target}`) ?? document.getElementById(`${id}-${ORIGINAL}`);
    next?.focus();
  }, [id, options.length, selected]);

  const remove = (option: PaletteOption) => {
    // When deleting the active palette, its colours remain active as CUSTOM (or another matching preset).
    pendingFocus.current = selected === option.id ? CUSTOM : selected;
    deletePalette(option.id);
    announce(announcement(m.deletedAnnounce));
  };

  return (
    <div className="palette stack">
      <fieldset className="choices palette__choices">
        <legend className="choices__legend">{m.legend}</legend>
        <div className="palette__options">
          {options.map((option) => (
            <span key={option.id} className="palette-chip">
              <label className="palette-chip__label" htmlFor={`${id}-${option.id}`}>
                <input
                  id={`${id}-${option.id}`}
                  className="choice__input"
                  type="radio"
                  name="palette"
                  value={option.id}
                  checked={option.id === selected}
                  onChange={() => setPalette(option.id === ORIGINAL ? null : option.colors)}
                />
                <span className="palette-chip__body">
                  <PaletteDots colors={option.colors} />
                  {option.name}
                </span>
              </label>
              {option.saved ? (
                <button
                  type="button"
                  className="palette-chip__delete"
                  aria-label={fmt(m.deleteAria, { name: option.name })}
                  onClick={() => remove(option)}
                >
                  <Glyph name="close" />
                </button>
              ) : null}
            </span>
          ))}
        </div>
      </fieldset>

      {/* A theme has its own roles and its own colours: start afresh. */}
      <PaletteWheel key={theme} colors={colors} worn={palette !== null} onChange={(next) => setPalette(next, { live: true })} />

      {manifest.canGlow ? (
        <Switch
          label={m.auroraLabel}
          description={m.auroraDescription}
          checked={colors.glow === true}
          onChange={(glow) => {
            const next = colorsOf({ ...colors, glow });
            setPalette(samePalette(next, original) ? null : next);
          }}
        />
      ) : null}

      {selected === CUSTOM ? (
        canSavePalette ? (
          <SavePalette
            onSave={(name) => {
              const savedId = savePalette(name, colors);
              if (savedId) pendingFocus.current = savedId;
              announce(announcement(m.savedAnnounce));
            }}
          />
        ) : (
          <p className="hint">{fmt(m.maxSavedHint, { max: MAX_SAVED_PALETTES })}</p>
        )
      ) : null}
    </div>
  );
}

function PaletteDots({ colors }: { colors: ThemePalette }) {
  return (
    <span className="palette-dots" aria-hidden="true" style={{ background: colors.base }}>
      <i style={{ background: colors.accent }} />
      <i style={{ background: colors.second }} />
    </span>
  );
}

function PaletteWheel({
  colors,
  worn,
  onChange,
}: {
  colors: ThemePalette;
  /** False while the theme shows its own colours (hand-tuned: nothing to say about them). */
  worn: boolean;
  onChange: (colors: ThemePalette) => void;
}) {
  const locale = useLocale();
  const m = useMessages(COMMON).palette;
  const { appearance } = useAppearance();
  const id = useId();
  const [role, setRole] = useState<PaletteRole>("base");
  // Black, white and greys carry no hue in `#rrggbb`: remember where the
  // cursor was, as long as it still stands for the same colour.
  const [cursor, setCursor] = useState<Hsl | null>(null);
  const color = colors[role];
  const hsl = cursor && hslToHex(cursor) === color ? cursor : hexToHsl(color);
  const [hue, saturation, lightness] = hsl;

  const pick = (next: Hsl) => {
    setCursor(next);
    onChange({ ...colors, [role]: hslToHex(next) });
  };

  const { scheme, adjusted } = deriveTheme(appearance.theme, colors);
  const roles = themeCopy(appearance.theme, locale).roles;
  const roleName = roles[role].toLowerCase();
  const darkened = scheme === "dark" ? role === "base" : role !== "base";

  return (
    <div className="palette__picker" role="group" aria-label={m.pickerAria}>
      <ColorWheel
        value={hsl}
        color={color}
        label={fmt(m.wheelAria, { role: roleName })}
        // Pure black and white show no hue: leave the ends of the slider.
        onChange={(h, s) => pick([h, s, s > 0 ? Math.min(92, Math.max(6, lightness)) : lightness])}
      />
      <div className="palette__fields">
        <fieldset className="choices choices--segmented">
          <legend className="visually-hidden">{m.roleLegendSr}</legend>
          <div className="choices__options">
            {PALETTE_ROLES.map((option) => (
              <label key={option} className="choice" htmlFor={`${id}-${option}`}>
                <input
                  id={`${id}-${option}`}
                  className="choice__input"
                  type="radio"
                  name="palette-role"
                  value={option}
                  checked={option === role}
                  onChange={() => {
                    setRole(option);
                    setCursor(null);
                  }}
                />
                <span className="choice__body">
                  <span className="choice__label palette__role">
                    <i aria-hidden="true" style={{ background: colors[option] }} />
                    {roles[option]}
                  </span>
                </span>
              </label>
            ))}
          </div>
        </fieldset>
        <div className="field">
          <label htmlFor={`${id}-lightness`} className="field__label">
            {m.lightnessLabel}
          </label>
          <input
            id={`${id}-lightness`}
            className="palette__lightness"
            type="range"
            min={0}
            max={100}
            step={1}
            value={Math.round(lightness)}
            aria-valuetext={fmt(m.lightnessValueText, { value: Math.round(lightness) })}
            style={{ "--range-mid": hslToHex([hue, saturation, 50]), "--range-color": color } as CSSProperties}
            onChange={(event) => pick([hue, saturation, Number(event.currentTarget.value)])}
          />
        </div>
        <HexField
          key={role}
          color={color}
          onChange={(hex) => {
            setCursor(null);
            onChange({ ...colors, [role]: hex });
          }}
        />
        {worn && adjusted[role] ? <p className="hint">{darkened ? m.adjustedDarkened : m.adjustedLightened}</p> : null}
      </div>
    </div>
  );
}

function HexField({ color, onChange }: { color: string; onChange: (hex: string) => void }) {
  const m = useMessages(COMMON).palette;
  const id = useId();
  const [text, setText] = useState(color);
  const [editing, setEditing] = useState(false);
  useEffect(() => {
    if (!editing) setText(color);
  }, [color, editing]);
  const invalid = editing && text.trim().length >= 7 && parseHex(text) === null;
  return (
    <div className="field palette__hex">
      <label htmlFor={id} className="field__label">
        {m.hexLabel}
      </label>
      <input
        id={id}
        className="input"
        type="text"
        value={text}
        maxLength={9}
        spellCheck={false}
        autoComplete="off"
        aria-invalid={invalid || undefined}
        onFocus={() => setEditing(true)}
        // An unfinished code goes back to the colour in use.
        onBlur={() => setEditing(false)}
        onChange={(event) => {
          const next = event.currentTarget.value;
          setText(next);
          // Six digits only: « #abc » may be the start of « #abcdef ».
          const hex = next.replace(/[#\s]/g, "").length === 6 ? parseHex(next) : null;
          if (hex) onChange(hex);
        }}
      />
    </div>
  );
}

function SavePalette({ onSave }: { onSave: (name: string) => void }) {
  const m = useMessages(COMMON).palette;
  const id = useId();
  const [name, setName] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (name.trim()) onSave(name);
  };
  return (
    <form className="field palette__save" onSubmit={submit}>
      <label htmlFor={id} className="field__label">
        {m.saveLabel}
      </label>
      <div className="btn-row">
        <input
          id={id}
          className="input"
          type="text"
          value={name}
          maxLength={MAX_PALETTE_NAME}
          placeholder={m.savePlaceholder}
          autoComplete="off"
          onChange={(event) => setName(event.currentTarget.value)}
        />
        <button type="submit" className="btn" disabled={!name.trim()}>
          {m.saveButton}
        </button>
      </div>
    </form>
  );
}
