// Dictionnaire: whole-word replacements of what Rambler writes.

import { LexiconList, RulesStatus, TryRules } from "../components/rules/RuleLists";
import { usePersonalRules } from "../components/rules/useRules";
import { useMessages } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { usePlatformInfo } from "../state/platform";
import { useSettings } from "../state/settings";
import { ScreenHeader } from "./ScreenHeader";

export function DictionaryScreen() {
  const m = useMessages(SCREENS);
  const { platform } = usePlatformInfo();
  const store = usePersonalRules();
  const { settings } = useSettings();
  const loaded = store.working !== null && store.stored !== null;

  return (
    <div className="screen">
      <ScreenHeader title={m.dictionary.title}>
        {platform.os === "macos"
          ? m.dictionary.leadMacos
          : platform.os === "linux"
            ? m.dictionary.leadLinux
            : m.dictionary.lead}
      </ScreenHeader>
      <RulesStatus store={store} />
      {store.loadError ? null : !loaded ? (
        <p className="muted">{m.common.loading}</p>
      ) : (
        <>
          <LexiconList store={store} faithful={settings?.profile === "faithful"} />
          {settings ? <TryRules settings={settings} placeholder={m.dictionary.tryPlaceholder} /> : null}
        </>
      )}
    </div>
  );
}
