// Live dictation state: shape icon + label + hint, voice bars and timer while
// listening, « Terminer » / « Annuler » for the active take (by take id), and
// « Dicter dans Sambler » when idle. The theme may add a decorative tile
// beside it (status art slot).

import { useEffect, useId, useRef, useState } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { EVENT_LEVEL, type UiState } from "../ipc/contract";
import { canStartTake, commandErrorText, describeStatus, isTakeActive } from "../labels/fr";
import { formatClock, TAKE_LIMIT_MS, TAKE_LIMIT_WARNING_MS } from "../lib/time";
import { useUiCommands } from "../state/commands";
import { usePlatformInfo } from "../state/platform";
import { useSettings } from "../state/settings";
import { useUiState } from "../state/ui";
import { useAction } from "../state/useAction";
import { ThemeStatusArt } from "../themes/slots";
import { FieldError, Keys } from "./controls";
import { Glyph, StatusIcon } from "./Icon";
import { Waveform } from "./Waveform";
import "./StatusCard.css";

interface Props {
  headingLevel?: 2 | 3;
  /** Offer « Dicter dans Sambler » while idle. */
  dictateLabel?: string;
}

/** How to start a take, with the shortcut drawn as keys. */
export function ShortcutHint({ gesture, shortcut }: { gesture: UiState["gesture"]; shortcut: string }) {
  const m = useMessages(COMMON).statusCard;
  switch (gesture) {
    case "hold":
      return (
        <>
          {m.holdBefore}
          <Keys shortcut={shortcut} />
          {m.holdAfter}
        </>
      );
    case "toggle":
      return (
        <>
          {m.toggleBefore}
          <Keys shortcut={shortcut} />
          {m.toggleAfter}
        </>
      );
    case "smart":
      return (
        <>
          {m.smartBefore}
          <Keys shortcut={shortcut} />
          {m.smartAfter}
        </>
      );
  }
}

export function StatusCard({ headingLevel = 2, dictateLabel }: Props) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const m = useMessages(COMMON).statusCard;
  const state = useUiState();
  const { settings } = useSettings();
  const commands = useUiCommands();
  const { run, error } = useAction();
  const dictate = useAction();
  const headingId = useId();
  const dictateHint = useId();
  const status = describeStatus(state, locale, platform.os);
  const active = isTakeActive(state);
  const phase = state.phase.kind;
  const take = state.take;
  const escapeCancels = settings?.cancelWithEscape ?? true;
  const startable = canStartTake(state.availability);
  const Heading = headingLevel === 2 ? "h2" : "h3";
  const resolvedDictateLabel = dictateLabel === undefined ? m.dictateInSambler : dictateLabel;

  // While a take runs, Escape in this window cancels it too (the global
  // Escape hotkey is native and only covers other windows' focus).
  useEffect(() => {
    if (!active || take === null || !escapeCancels) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) {
        event.preventDefault();
        void run(() => commands.cancelTake(take));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, take, escapeCancels, commands, run]);

  return (
    <section
      className={`live live--${status.shape}`}
      aria-labelledby={headingId}
      data-testid="status-card"
      data-phase={phase}
    >
      <Heading id={headingId} className="visually-hidden">
        {m.headingSr}
      </Heading>
      <div className="live__content">
        <div className="live__main">
          <span className="live__badge">
            <StatusIcon shape={status.shape} />
          </span>
          <div className="live__text">
            <p className="live__label">{status.label}</p>
            <p className="live__hint">
              {status.shape === "available" ? <ShortcutHint gesture={state.gesture} shortcut={state.shortcut} /> : status.hint}
            </p>
          </div>
          {phase === "listening" ? <ListeningTimer state={state} /> : null}
        </div>

        {phase === "listening" ? (
          <div className="live__wave">
            <Waveform event={EVENT_LEVEL} active bars={57} />
          </div>
        ) : phase === "finalizing" || phase === "preparing" ? (
          <div className="live__wave">
            <span className="live__dots" aria-hidden="true">
              <span />
              <span />
              <span />
            </span>
          </div>
        ) : null}

        {active && state.destination === "sambler" ? (
          <p className="live__note">{m.destinationSambler}</p>
        ) : null}

        {active && take !== null ? (
          <div className="live__actions">
            <div className="btn-row">
              {phase !== "finalizing" ? (
                <button type="button" className="btn btn--primary" onClick={() => void run(() => commands.finishTake(take))}>
                  <Glyph name="stop" />
                  {m.finish}
                </button>
              ) : null}
              <button type="button" className="btn" onClick={() => void run(() => commands.cancelTake(take))}>
                {m.cancel}
              </button>
            </div>
            {escapeCancels ? (
              <p className="live__note">
                <Keys shortcut="Escape" />
                {m.escapeNoteAfter}
              </p>
            ) : null}
          </div>
        ) : null}

        {!active && resolvedDictateLabel ? (
          <div className="live__actions">
            <button
              type="button"
              className="btn"
              onClick={() => void dictate.run(commands.dictateInSambler)}
              disabled={!startable}
              aria-describedby={dictateHint}
            >
              <Glyph name="mic" />
              {resolvedDictateLabel}
            </button>
            <p id={dictateHint} className={startable ? "visually-hidden" : "live__note"}>
              {startable ? m.dictateHintReady : m.dictateHintUnavailable}
            </p>
          </div>
        ) : null}
        {error ? <FieldError>{commandErrorText(error, undefined, locale)}</FieldError> : null}
        {dictate.error ? <FieldError>{commandErrorText(dictate.error, undefined, locale)}</FieldError> : null}
      </div>
      <ThemeStatusArt
        phase={phase}
        ready={phase === "idle" && state.availability.kind === "ready"}
        gesture={state.gesture}
        shortcut={state.shortcut}
      />
    </section>
  );
}

function ListeningTimer({ state }: { state: UiState }) {
  const m = useMessages(COMMON).statusCard;
  const announce = useAnnounce();
  const base = useRef({ ms: state.listeningMs ?? 0, at: Date.now() });
  const warned = useRef(false);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (state.listeningStartedAtMs == null) {
      base.current = { ms: state.listeningMs ?? 0, at: Date.now() };
    }
  }, [state.listeningMs, state.listeningStartedAtMs]);

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, []);

  const elapsed =
    state.listeningStartedAtMs != null
      ? Math.max(0, now - state.listeningStartedAtMs)
      : base.current.ms + Math.max(0, now - base.current.at);
  const nearLimit = elapsed >= TAKE_LIMIT_WARNING_MS;

  useEffect(() => {
    if (nearLimit && !warned.current) {
      warned.current = true;
      announce(announcement(m.timerNearLimitAnnounce));
    }
  }, [nearLimit, announce, m.timerNearLimitAnnounce]);

  return (
    <p className={nearLimit ? "live__timer live__timer--warning" : "live__timer"}>
      <span className="visually-hidden">{m.timerDurationSr}</span>
      <span className="live__clock">{formatClock(Math.min(elapsed, TAKE_LIMIT_MS))}</span>
      <span className="live__limit">{m.timerLimitSuffix}</span>
      {nearLimit ? <span className="live__limit-note">{m.timerNearLimitNote}</span> : null}
    </p>
  );
}
