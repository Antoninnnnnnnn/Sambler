// Result of the latest take, for every `TakeOutcome` variant. Text-free.

import { useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import type { TakeOutcome } from "../ipc/contract";
import { commandErrorText, describeOutcome, type OutcomeAction } from "../labels/fr";
import { useUiCommands } from "../state/commands";
import { useSafetyBlocked } from "../state/draftSafety";
import { useNavigation } from "../state/navigation";
import { usePlatformInfo } from "../state/platform";
import { useAction } from "../state/useAction";
import { FieldError } from "./controls";
import { Glyph } from "./Icon";
import { Notice } from "./Notice";

interface Props {
  outcome: TakeOutcome;
  hasDraft: boolean;
  headingLevel?: 2 | 3;
  /** Hide « Voir dans Récents » where the text is already on screen. */
  recentsVisible?: boolean;
}

export function OutcomeNotice({ outcome, hasDraft, headingLevel = 2, recentsVisible = false }: Props) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const m = useMessages(COMMON).outcomeActions;
  const blocked = useSafetyBlocked();
  const view = describeOutcome(outcome, hasDraft, outcome.kind === "no-text" && blocked, locale, platform.os);
  const commands = useUiCommands();
  const nav = useNavigation();
  const action = useAction();
  const actions = view.actions.filter((item) => !(recentsVisible && item === "open-recents"));

  const button = (item: OutcomeAction, primary: boolean) => {
    const className = primary ? "btn btn--sm btn--primary" : "btn btn--sm";
    switch (item) {
      case "open-recents":
        return (
          <button key={item} type="button" className={className} onClick={() => nav.go("home", "home-recents")}>
            {m.openRecents}
            <Glyph name="arrow-right" />
          </button>
        );
      case "dictate-in-sambler":
        return (
          <button key={item} type="button" className={className} onClick={() => void action.run(commands.dictateInSambler)}>
            <Glyph name="mic" />
            {m.dictateInSambler}
          </button>
        );
      case "open-mic-privacy":
        return (
          <button
            key={item}
            type="button"
            className={className}
            onClick={() => void action.run(commands.openMicPrivacySettings)}
          >
            {m.openMicPrivacy}
            <Glyph name="external" />
          </button>
        );
      case "enable-dictation":
        return (
          <button key={item} type="button" className={className} onClick={() => nav.openFirstRun("consent")}>
            {m.enableDictation}
          </button>
        );
      case "configure-access":
        return (
          <button key={item} type="button" className={className} onClick={() => nav.go("settings", "access")}>
            {m.configureAccess}
          </button>
        );
      case "retry":
        return (
          <button key={item} type="button" className={className} onClick={() => void action.run(commands.retryConnection)}>
            {m.retry}
          </button>
        );
    }
  };

  return (
    <Notice
      tone={view.tone}
      title={view.title}
      headingLevel={headingLevel}
      testId="outcome"
      quiet={view.tone === "success"}
      actions={actions.length ? actions.map((item, index) => button(item, index === 0)) : undefined}
    >
      {view.detail ? <p>{view.detail}</p> : null}
      {action.error ? <FieldError>{commandErrorText(action.error, undefined, locale)}</FieldError> : null}
    </Notice>
  );
}
