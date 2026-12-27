// Style: how recognized words become text. Naturel (light rules) or Fidèle
// (Rambler as is), the three light rules, a live preview through
// `preview_render`, the dictation commands (StyleScreenCommands) and the
// per-application styles (StyleScreenApps). Each change is saved at once and
// applies to the next take.

import { useEffect, useId, useState } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { Card, ChoiceGroup, FieldError, Switch } from "../components/controls";
import { RenderPreview } from "../components/RenderPreview";
import { settingSaveErrorText } from "../labels/fr";
import { textLang } from "../labels/history";
import { languageOption } from "../labels/languages";
import {
  MAX_RAMBLER_INSTRUCTIONS,
  nb,
  PROFILE_DESCRIPTIONS,
  PROFILE_LABELS,
  RAMBLER_INSTRUCTION_PRESETS,
  RAMBLER_INSTRUCTIONS_INTRO,
  TEXT_OPTION_DESCRIPTIONS,
  TEXT_OPTION_LABELS,
} from "../labels/style";
import { useSettings } from "../state/settings";
import { ScreenHeader } from "./ScreenHeader";
import { AppStylesCard } from "./StyleScreenApps";
import { VoiceCommandsCard } from "./StyleScreenCommands";
import "./StyleScreen.css";

const LIGHT_RULES = ["lightPunctuation", "typographicSpaces", "sentenceCase"] as const;

export function StyleScreen() {
  const { settings, errors, update, loadFailed, reload } = useSettings();
  const sampleId = useId();
  const language = settings?.language ?? "french";
  const [sample, setSample] = useState<string>(() => languageOption(language).sample);
  const [edited, setEdited] = useState(false);

  // Follow the dictation language until the person writes their own sample.
  useEffect(() => {
    if (!edited) setSample(languageOption(language).sample);
  }, [language, edited]);

  if (!settings) {
    return (
      <div className="screen style">
        <ScreenHeader title="Style" />
        {loadFailed ? (
          <div className="stack stack--tight">
            <FieldError>Les réglages n’ont pas pu être chargés.</FieldError>
            <div className="btn-row">
              <button type="button" className="btn" onClick={reload}>
                Réessayer
              </button>
            </div>
          </div>
        ) : (
          <p className="muted">Chargement…</p>
        )}
      </div>
    );
  }

  const faithful = settings.profile === "faithful";
  const textError = errors.text ? settingSaveErrorText(errors.text) : undefined;

  return (
    <div className="screen style">
      <ScreenHeader title="Style">
        {nb(
          "Choisissez comment vos mots deviennent du texte. Sambler ne change jamais vos mots : il retouche au plus la ponctuation, les espaces et les majuscules. S’applique à la prochaine dictée.",
        )}
      </ScreenHeader>

      <Card title="Votre style">
        <ChoiceGroup
          legend="Style"
          hideLegend
          name="profile"
          value={settings.profile}
          options={[
            { value: "natural", label: PROFILE_LABELS.natural, description: PROFILE_DESCRIPTIONS.natural },
            { value: "faithful", label: PROFILE_LABELS.faithful, description: PROFILE_DESCRIPTIONS.faithful },
          ]}
          onChange={(profile) => void update("profile", (s) => ({ ...s, profile }))}
          error={errors.profile ? settingSaveErrorText(errors.profile) : undefined}
        />
      </Card>

      <Card
        title="Règles du style Naturel"
        description={faithful ? "Ces règles sont ignorées en Fidèle." : "Trois retouches légères, chacune réversible."}
      >
        {LIGHT_RULES.map((key) => (
          <Switch
            key={key}
            label={TEXT_OPTION_LABELS[key]}
            description={TEXT_OPTION_DESCRIPTIONS[key]}
            checked={settings.text[key]}
            disabled={faithful}
            onChange={(value) => void update("text", (s) => ({ ...s, text: { ...s.text, [key]: value } }))}
          />
        ))}
        {textError ? <FieldError>{textError}</FieldError> : null}
      </Card>

      <Card title="Aperçu" description="Sans ouvrir le micro, avec vos réglages actuels, vos mots et vos expressions.">
        <div className="field">
          <label htmlFor={sampleId} className="field__label">
            Phrase telle que Rambler l’écrirait
          </label>
          <textarea
            id={sampleId}
            className="input style__sample"
            rows={2}
            maxLength={500}
            value={sample}
            spellCheck={false}
            lang={textLang(language)}
            dir="auto"
            onChange={(event) => {
              setEdited(true);
              setSample(event.currentTarget.value);
            }}
          />
          {edited ? (
            <div>
              <button
                type="button"
                className="link-btn"
                onClick={() => {
                  setEdited(false);
                  setSample(languageOption(language).sample);
                }}
              >
                Revenir à la phrase d’exemple
              </button>
            </div>
          ) : null}
        </div>
        <RenderPreview settings={settings} sample={sample} />
      </Card>

      <RamblerInstructionsCard />

      <VoiceCommandsCard />

      <AppStylesCard sample={sample} />
    </div>
  );
}

function RamblerInstructionsCard() {
  const { settings, errors, update } = useSettings();
  const announce = useAnnounce();
  const fieldId = useId();
  const stored = settings?.ramblerInstructions ?? "";
  const [draft, setDraft] = useState(stored);

  useEffect(() => {
    setDraft(stored);
  }, [stored]);

  if (!settings) return null;

  const trimmed = draft.trim();
  const dirty = trimmed !== stored.trim();
  const save = async (nextText: string) => {
    const clean = nextText.trim();
    if (clean === stored.trim()) {
      setDraft(clean);
      return;
    }
    const ok = await update("ramblerInstructions", (s) => ({ ...s, ramblerInstructions: clean }));
    if (ok) {
      announce(announcement(clean ? "Consignes Rambler enregistrées." : "Consignes Rambler effacées."));
    }
  };

  return (
    <Card title="Consignes pour Rambler (optionnel)" description={RAMBLER_INSTRUCTIONS_INTRO}>
      <div className="style__instructions-presets" role="group" aria-label="Exemples de consignes Rambler">
        {RAMBLER_INSTRUCTION_PRESETS.map((preset) => (
          <button
            key={preset.label}
            type="button"
            className="btn btn--sm"
            aria-pressed={stored.trim() === preset.text}
            onClick={() => {
              setDraft(preset.text);
              void save(preset.text);
            }}
          >
            {preset.label}
          </button>
        ))}
      </div>
      <div className="field">
        <label htmlFor={fieldId} className="field__label">
          Consigne envoyée à Rambler
        </label>
        <textarea
          id={fieldId}
          className="input style__instructions"
          rows={3}
          maxLength={MAX_RAMBLER_INSTRUCTIONS}
          placeholder="Ex. : Lorsque j’énumère plusieurs points, formate-les en liste à puces propre."
          value={draft}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onBlur={() => {
            if (dirty) void save(draft);
          }}
        />
        <div className="style__instructions-foot">
          <span className="hint">
            {draft.length} / {MAX_RAMBLER_INSTRUCTIONS}
          </span>
          <div className="btn-row">
            {stored.trim().length > 0 || draft.trim().length > 0 ? (
              <button
                type="button"
                className="btn btn--sm btn--ghost"
                onClick={() => {
                  setDraft("");
                  void save("");
                }}
              >
                Effacer
              </button>
            ) : null}
            {dirty ? (
              <button type="button" className="btn btn--sm btn--primary" onClick={() => void save(draft)}>
                Enregistrer
              </button>
            ) : null}
          </div>
        </div>
      </div>
      {errors.ramblerInstructions ? <FieldError>{settingSaveErrorText(errors.ramblerInstructions)}</FieldError> : null}
    </Card>
  );
}
