// Prise en main: what Google receives and the explicit « Activer la dictée
// avec Rambler », the look of the app, then the microphone and its level test, the Rambler access
// (only when none is configured), and a guided try with live status. Takes
// over the window until consent is given.

import { useEffect, useId, useRef, useState, type ReactNode, type RefObject } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { AccessForm, AccessSummary } from "../components/AccessForm";
import { AppearanceControls } from "../components/AppearanceSettings";
import { AvailabilityBanner } from "../components/AvailabilityBanner";
import { ChoiceGroup, FieldError, Keys } from "../components/controls";
import { AppMark, Glyph } from "../components/Icon";
import { MicrophonePicker } from "../components/Microphone";
import { OutcomeNotice } from "../components/OutcomeNotice";
import { RecentList } from "../components/RecentList";
import { ShortcutField } from "../components/ShortcutField";
import { StatusCard } from "../components/StatusCard";
import { fmt, useLocale, useMessages, type Locale } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { commandErrorText, hasConsent } from "../labels/fr";
import { useAccess } from "../state/access";
import { useUiCommands } from "../state/commands";
import type { FirstRunStep } from "../state/navigation";
import { MacPermissionsCard, usePlatformInfo, WaylandSetupCard } from "../state/platform";
import { useRecents } from "../state/recents";
import { useSettings } from "../state/settings";
import { useUiState } from "../state/ui";
import { useAction } from "../state/useAction";
import "./FirstRun.css";

// A no-break space in "14 h": the hour never splits across lines.
export const TRY_SENTENCE = "Rendez-vous jeudi à 14\u00A0h";

interface Props {
  initialStep?: FirstRunStep;
  /**
   * Opened by the person (sidebar, banner, settings) rather than at startup:
   * the step title takes the focus and the flow can be closed. At startup the
   * flow takes over until consent is given.
   */
  openedByPerson?: boolean;
  onClose: () => void;
}

export function FirstRun({ initialStep = "consent", openedByPerson = false, onClose }: Props) {
  const m = useMessages(SCREENS);
  const state = useUiState();
  const { status } = useAccess();
  const [step, setStep] = useState<FirstRunStep>(initialStep);
  // The access step is shown only when no access is configured; decided once
  // so that saving the access does not remove the step being shown.
  const [includeAccess, setIncludeAccess] = useState<boolean | null>(() =>
    status ? !status.configured || initialStep === "access" : null,
  );
  useEffect(() => {
    if (includeAccess === null && status) setIncludeAccess(!status.configured);
  }, [includeAccess, status]);

  const steps: FirstRunStep[] = [
    "consent",
    "appearance",
    "microphone",
    ...(includeAccess !== false ? (["access"] as const) : []),
    "try",
  ];
  const titleRef = useRef<HTMLHeadingElement>(null);
  const focusedStep = useRef<FirstRunStep | null>(openedByPerson ? null : initialStep);
  const index = Math.max(0, steps.indexOf(step));
  const consent = hasConsent(state.availability);
  const closable = consent || openedByPerson;

  // Move focus to the new step's title so screen readers read it.
  useEffect(() => {
    if (focusedStep.current === step) return;
    focusedStep.current = step;
    titleRef.current?.focus();
  }, [step]);

  const next = () => setStep(steps[Math.min(index + 1, steps.length - 1)]);
  const back = () => setStep(steps[Math.max(index - 1, 0)]);

  return (
    <div className="onboard">
      <main className="onboard__main" id="main">
        <div className="onboard__panel">
          <div className="onboard__top">
            <ol className="onboard__steps" aria-label={m.firstRun.stepsAriaLabel}>
              {steps.map((item, position) => (
                <li
                  key={item}
                  className={position === index ? "is-current" : position < index ? "is-done" : undefined}
                  aria-current={position === index ? "step" : undefined}
                >
                  <span className="onboard__dot" aria-hidden="true">
                    {position < index ? <Glyph name="check" /> : position + 1}
                  </span>
                  <span className="onboard__step-name">
                    {m.firstRun.steps[item]}
                    {position < index ? <span className="visually-hidden">{m.firstRun.stepDoneSr}</span> : null}
                  </span>
                </li>
              ))}
            </ol>
            <p className="onboard__counter">
              {fmt(m.firstRun.stepCounter, { current: index + 1, total: steps.length })}
            </p>
            {closable ? (
              <button type="button" className="btn btn--sm btn--ghost onboard__close" onClick={onClose}>
                {m.firstRun.close}
              </button>
            ) : null}
          </div>

          {step === "consent" ? (
            <ConsentStep titleRef={titleRef} onNext={next} />
          ) : step === "appearance" ? (
            <AppearanceStep titleRef={titleRef} onNext={next} onBack={back} />
          ) : step === "microphone" ? (
            <MicrophoneStep titleRef={titleRef} onNext={next} onBack={back} />
          ) : step === "access" ? (
            <AccessStep titleRef={titleRef} onNext={next} onBack={back} />
          ) : (
            <TryStep titleRef={titleRef} onBack={back} onDone={onClose} />
          )}
        </div>
      </main>
    </div>
  );
}

type TitleRef = RefObject<HTMLHeadingElement | null>;

function StepTitle({ titleRef, children }: { titleRef: TitleRef; children: ReactNode }) {
  return (
    <h1 ref={titleRef} tabIndex={-1} className="onboard__title">
      {children}
    </h1>
  );
}

function StepNav({
  onBack,
  onNext,
  nextLabel,
  nextPrimary = true,
  extra,
}: {
  onBack?: () => void;
  onNext?: () => void;
  nextLabel?: string;
  nextPrimary?: boolean;
  extra?: ReactNode;
}) {
  const m = useMessages(SCREENS);
  const label = nextLabel ?? m.firstRun.continue;
  return (
    <div className="onboard__nav">
      {onBack ? (
        <button type="button" className="btn btn--ghost" onClick={onBack}>
          {m.firstRun.back}
        </button>
      ) : (
        <span />
      )}
      <div className="btn-row">
        {extra}
        {onNext ? (
          <button type="button" className={nextPrimary ? "btn btn--primary btn--lg" : "btn btn--lg"} onClick={onNext}>
            {label}
            {nextPrimary ? <Glyph name="arrow-right" /> : null}
          </button>
        ) : null}
      </div>
    </div>
  );
}

function ConsentStep({ titleRef, onNext }: { titleRef: TitleRef; onNext: () => void }) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const macos = platform.os === "macos";
  const m = useMessages(SCREENS);
  const state = useUiState();
  const { settings, update } = useSettings();
  const commands = useUiCommands();
  const announce = useAnnounce();
  const action = useAction();
  const consent = hasConsent(state.availability);
  const sentId = useId();
  const keptId = useId();

  const selectUiLanguage = (nextLocale: Locale) => {
    if (!settings || locale === nextLocale) return;
    void update("uiLanguage", (s) => ({
      ...s,
      uiLanguage: nextLocale,
      ...(!consent ? { language: nextLocale === "en" ? "english" : "french" } : {}),
    }));
  };

  const enable = async () => {
    const result = await action.run(() => commands.setConsent(true));
    // `save-failed`: enabled for this session, only the disk write failed.
    if (result.ok || result.error.code === "save-failed") {
      announce(announcement(m.firstRun.consent.enabledAnnouncement));
      onNext();
    }
  };

  return (
    <div className="onboard__step">
      <div className="btn-row" role="group" aria-label={m.firstRun.languageSwitcherLabel}>
        <button
          type="button"
          className={locale === "fr" ? "btn btn--sm" : "btn btn--sm btn--ghost"}
          aria-pressed={locale === "fr"}
          lang="fr"
          disabled={!settings}
          onClick={() => selectUiLanguage("fr")}
        >
          Français
        </button>
        <button
          type="button"
          className={locale === "en" ? "btn btn--sm" : "btn btn--sm btn--ghost"}
          aria-pressed={locale === "en"}
          lang="en"
          disabled={!settings}
          onClick={() => selectUiLanguage("en")}
        >
          English
        </button>
      </div>
      {/* Once enabled, the confirmation takes the mark's place. */}
      {consent ? null : (
        <div className="onboard__hero">
          <AppMark className="onboard__mark" />
        </div>
      )}
      <StepTitle titleRef={titleRef}>{m.firstRun.consent.title}</StepTitle>
      <p className="onboard__lead">{m.firstRun.consent.lead}</p>
      <div className="onboard__columns">
        <section className="onboard__card" aria-labelledby={sentId}>
          <h2 id={sentId} className="onboard__card-title">
            <Glyph name="globe" />
            {m.firstRun.consent.sentTitle}
          </h2>
          <ul>
            <li>{m.firstRun.consent.sentItem1}</li>
            <li>{m.firstRun.consent.sentItem2}</li>
            <li>{m.firstRun.consent.sentItem3}</li>
            <li>{m.firstRun.consent.sentItem4}</li>
          </ul>
        </section>
        <section className="onboard__card" aria-labelledby={keptId}>
          <h2 id={keptId} className="onboard__card-title">
            <Glyph name="shield" />
            {macos ? m.firstRun.consent.keptTitleMacos : m.firstRun.consent.keptTitle}
          </h2>
          <ul>
            <li>{m.firstRun.consent.keptItem1}</li>
            <li>{m.firstRun.consent.keptItem2}</li>
            <li>{m.firstRun.consent.keptItem3}</li>
            <li>{m.firstRun.consent.keptItem4}</li>
          </ul>
        </section>
      </div>
      <p className="onboard__small">
        <strong>{m.firstRun.consent.cancelStrong}</strong>
        {m.firstRun.consent.cancelNote}
      </p>
      {consent ? (
        <>
          <p className="onboard__done">
            <Glyph name="check" />
            {macos ? m.firstRun.consent.alreadyEnabledMacos : m.firstRun.consent.alreadyEnabled}
          </p>
          <StepNav onNext={onNext} />
        </>
      ) : (
        <>
          {action.error ? <FieldError>{commandErrorText(action.error, undefined, locale)}</FieldError> : null}
          <StepNav
            extra={
              <button
                type="button"
                className="btn btn--primary btn--lg"
                onClick={() => void enable()}
                aria-disabled={action.busy || undefined}
              >
                {m.firstRun.consent.enableButton}
              </button>
            }
          />
        </>
      )}
    </div>
  );
}

function AppearanceStep({ titleRef, onNext, onBack }: { titleRef: TitleRef; onNext: () => void; onBack: () => void }) {
  const m = useMessages(SCREENS);
  return (
    <div className="onboard__step">
      <StepTitle titleRef={titleRef}>{m.firstRun.appearance.title}</StepTitle>
      <p className="onboard__lead">{m.firstRun.appearance.lead}</p>
      <div className="onboard__card onboard__appearance">
        <AppearanceControls />
      </div>
      <StepNav onBack={onBack} onNext={onNext} />
    </div>
  );
}

function MicrophoneStep({ titleRef, onNext, onBack }: { titleRef: TitleRef; onNext: () => void; onBack: () => void }) {
  const m = useMessages(SCREENS);
  return (
    <div className="onboard__step">
      <StepTitle titleRef={titleRef}>{m.firstRun.microphone.title}</StepTitle>
      <p className="onboard__lead">{m.firstRun.microphone.lead}</p>
      <div className="onboard__card">
        <MicrophonePicker />
      </div>
      <StepNav onBack={onBack} onNext={onNext} />
    </div>
  );
}

function AccessStep({ titleRef, onNext, onBack }: { titleRef: TitleRef; onNext: () => void; onBack: () => void }) {
  const { platform } = usePlatformInfo();
  const macos = platform.os === "macos";
  const m = useMessages(SCREENS);
  const { status, loadFailed, refresh } = useAccess();
  return (
    <div className="onboard__step">
      <StepTitle titleRef={titleRef}>{m.firstRun.access.title}</StepTitle>
      {status === null ? (
        loadFailed ? (
          <div className="stack">
            <FieldError>{m.firstRun.access.loadFailed}</FieldError>
            <div className="btn-row">
              <button type="button" className="btn" onClick={refresh}>
                {m.common.retry}
              </button>
            </div>
          </div>
        ) : (
          <p className="muted">{m.common.loading}</p>
        )
      ) : status.configured ? (
        <>
          <p className="onboard__lead">
            {macos ? m.firstRun.access.configuredLeadMacos : m.firstRun.access.configuredLead}
          </p>
          <div className="onboard__card">
            <AccessSummary status={status} />
          </div>
        </>
      ) : (
        <>
          <p className="onboard__lead">{m.firstRun.access.setupLead}</p>
          <div className="onboard__card">
            <AccessForm onSaved={onNext} submitLabel={m.firstRun.access.submitLabel} />
          </div>
        </>
      )}
      <StepNav
        onBack={onBack}
        onNext={onNext}
        nextLabel={status?.configured ? m.firstRun.continue : m.firstRun.later}
        nextPrimary={Boolean(status?.configured)}
      />
      {status && !status.configured ? <p className="hint onboard__aside">{m.firstRun.access.asideNoAccess}</p> : null}
    </div>
  );
}

function TryStep({ titleRef, onBack, onDone }: { titleRef: TitleRef; onBack: () => void; onDone: () => void }) {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const state = useUiState();
  const { settings, update, errors } = useSettings();
  const recents = useRecents();
  const outcomeId = useId();
  const othersId = useId();
  const minutes = settings?.draftMinutes ?? 10;
  const gesture = settings?.gesture ?? state.gesture;
  const shortcut = settings?.shortcut ?? state.shortcut;
  const trySentence = m.firstRun.try.sentence;
  const shortcutKeyChips = <Keys shortcut={shortcut} />;

  return (
    <div className="onboard__step">
      <StepTitle titleRef={titleRef}>{m.firstRun.try.title}</StepTitle>
      <p className="onboard__instruction" data-testid="try-instruction">
        {gesture === "hold" ? (
          <>
            {m.firstRun.try.holdBefore}
            {shortcutKeyChips}
            {m.firstRun.try.holdMiddle}
            <span className="onboard__phrase">
              {m.firstRun.try.quoteOpen}
              {trySentence}
              {m.firstRun.try.quoteClose}
            </span>
            {m.firstRun.try.holdAfter}
          </>
        ) : gesture === "smart" ? (
          <>
            {m.firstRun.try.smartBefore}
            {shortcutKeyChips}
            {m.firstRun.try.smartMiddle}
            <span className="onboard__phrase">
              {m.firstRun.try.quoteOpen}
              {trySentence}
              {m.firstRun.try.quoteClose}
            </span>
            {m.firstRun.try.smartAfter}
          </>
        ) : (
          <>
            {m.firstRun.try.toggleBefore}
            {shortcutKeyChips}
            {m.firstRun.try.toggleMiddle}
            <span className="onboard__phrase">
              {m.firstRun.try.quoteOpen}
              {trySentence}
              {m.firstRun.try.quoteClose}
            </span>
            {m.firstRun.try.toggleAfter}
          </>
        )}
      </p>

      <div className="onboard__try">
        <div className="onboard__try-main">
          <AvailabilityBanner headingLevel={2} />
          <StatusCard headingLevel={2} dictateLabel={m.firstRun.try.dictateInSambler} />
          <WaylandSetupCard headingLevel={2} />
          <MacPermissionsCard headingLevel={2} />

          {state.lastOutcome ? (
            <section aria-labelledby={outcomeId} className="onboard__result">
              <h2 id={outcomeId} className="visually-hidden">
                {m.firstRun.try.outcomeHeading}
              </h2>
              <OutcomeNotice
                outcome={state.lastOutcome}
                hasDraft={state.draft !== null}
                headingLevel={3}
                recentsVisible={state.draft !== null}
              />
            </section>
          ) : null}
          {state.draft || (recents.items?.length ?? 0) > 0 ? (
            <RecentList store={recents} minutes={minutes} title={m.firstRun.try.obtainedTitle} newestOnly />
          ) : null}
        </div>

        <section className="onboard__card stack" aria-labelledby={othersId}>
          <h2 id={othersId} className="onboard__card-title">
            {m.firstRun.try.shortcutCardTitle}
          </h2>
          <p className="hint">{m.firstRun.try.shortcutCardHint}</p>
          {settings ? (
            <div className="onboard__options">
              <ShortcutField
                label={m.firstRun.try.shortcutLabel}
                value={settings.shortcut}
                onChange={(shortcut) => update("shortcut", (s) => ({ ...s, shortcut }))}
                error={errors.shortcut}
              />
              <ChoiceGroup
                legend={m.firstRun.try.gestureLegend}
                name="gesture"
                variant="segmented"
                value={settings.gesture}
                options={[
                  { value: "hold", label: m.firstRun.try.gestureHold },
                  { value: "toggle", label: m.firstRun.try.gestureToggle },
                  { value: "smart", label: m.firstRun.try.gestureSmart },
                ]}
                onChange={(gesture) => void update("gesture", (s) => ({ ...s, gesture }))}
                error={errors.gesture ? commandErrorText(errors.gesture, undefined, locale) : undefined}
              />
            </div>
          ) : null}
          <p className="hint">
            {m.firstRun.try.cancelHintBefore}
            <Keys shortcut="Escape" />
            {m.firstRun.try.cancelHintAfter}
          </p>
        </section>
      </div>

      <StepNav onBack={onBack} onNext={onDone} nextLabel={m.firstRun.finish} />
    </div>
  );
}
