// Style: how recognized words become text. Naturel (light rules) or Fidèle
// (Rambler as is), the three light rules, a live preview through
// `preview_render`, the dictation commands (StyleScreenCommands) and the
// per-application styles (StyleScreenApps). Each change is saved at once and
// applies to the next take.

import { useEffect, useId, useState } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { Card, ChoiceGroup, FieldError, Switch } from "../components/controls";
import { RenderPreview } from "../components/RenderPreview";
import { useLocale, useMessages } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { settingSaveErrorText } from "../labels/fr";
import { textLang } from "../labels/history";
import { previewSample } from "../labels/languages";
import {
  MAX_RAMBLER_INSTRUCTIONS,
  profileDescriptions,
  profileLabels,
  ramblerInstructionPresets,
  ramblerInstructionsIntro,
  textOptionDescriptions,
  textOptionLabels,
} from "../labels/style";
import { useSettings } from "../state/settings";
import { ScreenHeader } from "./ScreenHeader";
import { AppStylesCard } from "./StyleScreenApps";
import { VoiceCommandsCard } from "./StyleScreenCommands";
import "./StyleScreen.css";

const LIGHT_RULES = ["lightPunctuation", "typographicSpaces", "sentenceCase"] as const;

export function StyleScreen() {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const { settings, errors, update, loadFailed, reload } = useSettings();
  const sampleId = useId();
  const language = settings?.language ?? "french";
  const [sample, setSample] = useState<string>(() => previewSample(language, locale));
  const [edited, setEdited] = useState(false);

  // Follow the dictation language until the person writes their own sample.
  useEffect(() => {
    if (!edited) setSample(previewSample(language, locale));
  }, [language, locale, edited]);

  if (!settings) {
    return (
      <div className="screen style">
        <ScreenHeader title={m.style.title} />
        {loadFailed ? (
          <div className="stack stack--tight">
            <FieldError>{m.style.loadFailed}</FieldError>
            <div className="btn-row">
              <button type="button" className="btn" onClick={reload}>
                {m.common.retry}
              </button>
            </div>
          </div>
        ) : (
          <p className="muted">{m.common.loading}</p>
        )}
      </div>
    );
  }

  const faithful = settings.profile === "faithful";
  const textError = errors.text ? settingSaveErrorText(errors.text, locale) : undefined;
  const profiles = profileLabels(locale);
  const profileDescs = profileDescriptions(locale);
  const optionLabels = textOptionLabels(locale);
  const optionDescs = textOptionDescriptions(locale);

  return (
    <div className="screen style">
      <ScreenHeader title={m.style.title}>{m.style.lead}</ScreenHeader>

      <Card title={m.style.profileCardTitle}>
        <ChoiceGroup
          legend={m.style.profileLegend}
          hideLegend
          name="profile"
          value={settings.profile}
          options={[
            { value: "natural", label: profiles.natural, description: profileDescs.natural },
            { value: "faithful", label: profiles.faithful, description: profileDescs.faithful },
          ]}
          onChange={(profile) => void update("profile", (s) => ({ ...s, profile }))}
          error={errors.profile ? settingSaveErrorText(errors.profile, locale) : undefined}
        />
      </Card>

      <Card
        title={m.style.naturalRulesTitle}
        description={faithful ? m.style.naturalRulesIgnored : m.style.naturalRulesDesc}
      >
        {LIGHT_RULES.map((key) => (
          <Switch
            key={key}
            label={optionLabels[key]}
            description={optionDescs[key]}
            checked={settings.text[key]}
            disabled={faithful}
            onChange={(value) => void update("text", (s) => ({ ...s, text: { ...s.text, [key]: value } }))}
          />
        ))}
        {textError ? <FieldError>{textError}</FieldError> : null}
      </Card>

      <Card title={m.style.previewTitle} description={m.style.previewDesc}>
        <div className="field">
          <label htmlFor={sampleId} className="field__label">
            {m.style.sampleLabel}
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
                  setSample(previewSample(language, locale));
                }}
              >
                {m.style.sampleReset}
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
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const { settings, errors, update } = useSettings();
  const announce = useAnnounce();
  const fieldId = useId();
  const stored = settings?.ramblerInstructions ?? "";
  const [draft, setDraft] = useState(stored);

  useEffect(() => {
    setDraft(stored);
  }, [stored]);

  if (!settings) return null;

  const faithful = settings.profile === "faithful";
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
      announce(
        announcement(clean ? m.style.instructions.savedAnnouncement : m.style.instructions.clearedAnnouncement),
      );
    }
  };

  return (
    <Card
      title={m.style.instructions.title}
      description={faithful ? m.style.instructions.faithfulNote : ramblerInstructionsIntro(locale)}
    >
      <div className="style__instructions-presets" role="group" aria-label={m.style.instructions.presetsAria}>
        {ramblerInstructionPresets(locale).map((preset) => (
          <button
            key={preset.label}
            type="button"
            className="btn btn--sm"
            aria-pressed={stored.trim() === preset.text}
            disabled={faithful}
            onMouseDown={(event) => event.preventDefault()}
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
          {m.style.instructions.fieldLabel}
        </label>
        <textarea
          id={fieldId}
          className="input style__instructions"
          rows={3}
          maxLength={MAX_RAMBLER_INSTRUCTIONS}
          placeholder={m.style.instructions.placeholder}
          value={draft}
          disabled={faithful}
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
                disabled={faithful}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => {
                  setDraft("");
                  void save("");
                }}
              >
                {m.common.clear}
              </button>
            ) : null}
            {dirty ? (
              <button
                type="button"
                className="btn btn--sm btn--primary"
                disabled={faithful}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => void save(draft)}
              >
                {m.common.save}
              </button>
            ) : null}
          </div>
        </div>
      </div>
      {errors.ramblerInstructions ? (
        <FieldError>{settingSaveErrorText(errors.ramblerInstructions, locale)}</FieldError>
      ) : null}
    </Card>
  );
}
