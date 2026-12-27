// Raccourcis vocaux: say a trigger phrase, get a literal text (multi-line).

import { ExpressionList, RulesStatus, TryRules } from "../components/rules/RuleLists";
import { usePersonalRules } from "../components/rules/useRules";
import { useMessages } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { useSettings } from "../state/settings";
import { ScreenHeader } from "./ScreenHeader";

export function ShortcutsScreen() {
  const m = useMessages(SCREENS);
  const store = usePersonalRules();
  const { settings } = useSettings();
  const loaded = store.working !== null && store.stored !== null;

  return (
    <div className="screen">
      <ScreenHeader title={m.shortcuts.title}>{m.shortcuts.lead}</ScreenHeader>
      <RulesStatus store={store} />
      {store.loadError ? null : !loaded ? (
        <p className="muted">{m.common.loading}</p>
      ) : (
        <>
          <ExpressionList store={store} faithful={settings?.profile === "faithful"} />
          {settings ? <TryRules settings={settings} placeholder={m.shortcuts.tryPlaceholder} /> : null}
        </>
      )}
    </div>
  );
}
