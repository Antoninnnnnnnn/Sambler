// Style > Commandes de dictée: the switch (`text.voiceCommands`), the fixed
// list from `get_voice_commands` (what is said, what is written), the reminder
// that line breaks need the paste insertion, and a preview. Applied natively
// in Naturel only, for a French dictation. Degrades when the native side
// predates the commands (no `voiceCommands` field, or the command fails).

import { useCallback, useEffect, useState } from "react";
import { Card, FieldError, Switch } from "../components/controls";
import { Glyph } from "../components/Icon";
import { RenderPreview } from "../components/RenderPreview";
import { useLocale, useMessages } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { useBridge } from "../ipc/bridge";
import type { VoiceCommand } from "../ipc/contract";
import { settingSaveErrorText } from "../labels/fr";
import {
  lineBreakReminder,
  voiceCommandsIntro,
  voiceCommandsListFailed,
  voiceCommandsSample,
  voiceCommandsSwitchText,
  voiceCommandsUnsupported,
} from "../labels/style";
import { useNavigation } from "../state/navigation";
import { usePlatformInfo } from "../state/platform";
import { useSettings } from "../state/settings";

export function VoiceCommandsCard() {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const m = useMessages(SCREENS);
  const bridge = useBridge();
  const nav = useNavigation();
  const { settings, errors, update } = useSettings();
  const [commands, setCommands] = useState<VoiceCommand[] | null>(null);
  const [failed, setFailed] = useState(false);

  const language = settings?.language;
  const load = useCallback(() => {
    if (!language) return;
    setFailed(false);
    bridge
      .invoke("get_voice_commands", { language })
      .then(setCommands)
      .catch(() => {
        setCommands(null);
        setFailed(true);
      });
  }, [bridge, language]);

  useEffect(() => {
    load();
  }, [load, locale]);

  if (!settings) return null;
  const enabled = settings.text.voiceCommands;
  const intro = voiceCommandsIntro(locale);

  if (typeof enabled !== "boolean") {
    return (
      <Card title={m.style.commands.title} description={intro} className="voice-card" testId="voice-commands">
        <p className="style-note">
          <Glyph name="return" />
          <span>{voiceCommandsUnsupported(locale)}</span>
        </p>
      </Card>
    );
  }

  const faithful = settings.profile === "faithful";
  const typing = settings.insertion === "typing";
  const sample = voiceCommandsSample(settings.language, locale);
  const sampleLang =
    settings.language === "english" || (settings.language !== "french" && locale === "en") ? "en" : "fr";

  return (
    <Card title={m.style.commands.title} description={intro} className="voice-card" testId="voice-commands">
      <Switch
        label={m.style.commands.switchLabel}
        description={voiceCommandsSwitchText(settings.profile, settings.language, locale)}
        checked={enabled}
        disabled={faithful}
        onChange={(voiceCommands) => void update("text", (s) => ({ ...s, text: { ...s.text, voiceCommands } }))}
        error={errors.text ? settingSaveErrorText(errors.text, locale) : undefined}
      />

      {commands && commands.length > 0 ? (
        <div className={faithful ? "voice-commands voice-commands--off" : "voice-commands"}>
          <p className="voice-commands__head" aria-hidden="true">
            <span>{m.style.commands.youSay}</span>
            <span>{m.style.commands.samblerWrites}</span>
          </p>
          <dl className="voice-commands__list">
            {commands.map((command) => (
              <div key={command.spoken} className="voice-command">
                <dt className="voice-command__spoken">
                  {m.style.commands.quoteOpen}
                  {command.spoken}
                  {m.style.commands.quoteClose}
                </dt>
                <dd className="voice-command__effect">
                  <span className="voice-command__result" aria-hidden="true">
                    {command.result}
                  </span>
                  <span className="voice-command__desc">{command.description}</span>
                </dd>
              </div>
            ))}
          </dl>
        </div>
      ) : failed ? (
        <div className="btn-row">
          <FieldError>{voiceCommandsListFailed(locale)}</FieldError>
          <button type="button" className="btn btn--sm" onClick={load}>
            {m.common.retry}
          </button>
        </div>
      ) : null}

      <div className={typing ? "style-note style-note--warning" : "style-note"} data-testid="line-break-reminder">
        <Glyph name="return" />
        <p>
          {lineBreakReminder(typing, locale, platform.os)}{" "}
          <button type="button" className="link-btn" onClick={() => nav.go("settings", "insertion")}>
            {typing ? m.style.commands.chooseInsertion : m.style.commands.viewInsertion}
          </button>
        </p>
      </div>

      <RenderPreview
        settings={settings}
        sample={sample}
        sampleLang={sampleLang}
        caption={m.style.previewTitle}
        labels={{ raw: m.style.commands.youSay, result: m.style.commands.samblerWrites }}
        testId="voice-commands-preview"
      />
    </Card>
  );
}
