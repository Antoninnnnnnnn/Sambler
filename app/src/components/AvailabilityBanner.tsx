// "Dictée indisponible" with its human reason and « Réessayer », or the
// call to action when consent or access is missing. Nothing while ready.

import { useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { commandErrorText, unavailableReasonText } from "../labels/fr";
import { useUiCommands } from "../state/commands";
import { useNavigation } from "../state/navigation";
import { usePlatformInfo } from "../state/platform";
import { useUiState } from "../state/ui";
import { useAction } from "../state/useAction";
import { FieldError } from "./controls";
import { Notice } from "./Notice";

export function AvailabilityBanner({ headingLevel = 2 }: { headingLevel?: 2 | 3 }) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const m = useMessages(COMMON).availability;
  const { availability } = useUiState();
  const commands = useUiCommands();
  const nav = useNavigation();
  const retry = useAction();

  switch (availability.kind) {
    case "ready":
    case "connecting":
      return null;
    case "needs-consent":
      return (
        <Notice
          tone="info"
          title={m.needsConsentTitle}
          headingLevel={headingLevel}
          testId="availability-banner"
          actions={
            <button type="button" className="btn btn--sm btn--primary" onClick={() => nav.openFirstRun("consent")}>
              {m.needsConsentAction}
            </button>
          }
        >
          <p>{m.needsConsentBody}</p>
        </Notice>
      );
    case "needs-access":
      return (
        <Notice
          tone="info"
          title={m.needsAccessTitle}
          headingLevel={headingLevel}
          testId="availability-banner"
          actions={
            <button type="button" className="btn btn--sm btn--primary" onClick={() => nav.go("settings", "access")}>
              {m.needsAccessAction}
            </button>
          }
        >
          <p>{m.needsAccessBody}</p>
        </Notice>
      );
    case "unavailable": {
      const accessProblem = availability.reason === "access-refused" || availability.reason === "invalid-access";
      return (
        <Notice
          tone="error"
          title={m.unavailableTitle}
          headingLevel={headingLevel}
          testId="availability-banner"
          actions={
            <>
              <button
                type="button"
                className="btn btn--sm btn--primary"
                aria-disabled={retry.busy || undefined}
                onClick={() => {
                  if (!retry.busy) void retry.run(commands.retryConnection);
                }}
              >
                {retry.busy ? m.retrying : m.retry}
              </button>
              {accessProblem ? (
                <button type="button" className="btn btn--sm" onClick={() => nav.go("settings", "access")}>
                  {m.editAccess}
                </button>
              ) : null}
            </>
          }
        >
          <p>{unavailableReasonText(availability.reason, locale, platform.os)}</p>
          <p>{m.stillAvailable}</p>
          {retry.error ? <FieldError>{commandErrorText(retry.error, undefined, locale)}</FieldError> : null}
        </Notice>
      );
    }
  }
}
