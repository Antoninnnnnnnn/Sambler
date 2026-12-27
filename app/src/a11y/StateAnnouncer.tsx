// Announces phase, outcome and availability changes in the active locale.
// Built only from the text-free UiState (plus the draft's "blocked" flag, a
// part status): dictated words never reach the live region.

import { useEffect, useRef, useState } from "react";
import { fmt, useLocale, type Locale } from "../i18n";
import { COMMON } from "../i18n/common";
import type { PlatformOs, UiState } from "../ipc/contract";
import { describeOutcome, unavailableReasonText, type OutcomeView } from "../labels/fr";
import { useDraftSafety } from "../state/draftSafety";
import { usePlatformInfo } from "../state/platform";
import { useUiState } from "../state/ui";
import { announcement, useAnnounce } from "./announcer";

function phaseAnnouncement(kind: UiState["phase"]["kind"], locale: Locale): string | null {
  const m = COMMON[locale].announcer;
  switch (kind) {
    case "idle":
      return null;
    case "preparing":
      return m.preparing;
    case "listening":
      return m.listening;
    case "finalizing":
      return m.finalizing;
  }
}

function outcomeKey(state: UiState): string {
  return state.lastOutcome ? JSON.stringify(state.lastOutcome) : "";
}

function availabilityKey(state: UiState): string {
  const availability = state.availability;
  return availability.kind === "unavailable" ? `unavailable:${availability.reason}` : availability.kind;
}

/** Title and detail as one spoken sentence. */
export function outcomeSentence(view: OutcomeView): string {
  const title = /[.!?…]$/.test(view.title) ? view.title : `${view.title}.`;
  return view.detail ? `${title} ${view.detail}` : title;
}

export interface Change {
  messages: string[];
  /**
   * A `no-text` outcome that left a draft: its wording depends on whether
   * Rambler's safety filter blocked a passage, known once the check ends.
   */
  deferredOutcome: boolean;
}

/**
 * Localized sentences describing what changed between two states.
 * `needsSafetyCheck`: the new outcome waits for the safety-filter check.
 */
export function describeChange(
  before: UiState,
  after: UiState,
  needsSafetyCheck = false,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): Change {
  const m = COMMON[locale].announcer;
  const messages: string[] = [];
  let deferredOutcome = false;

  if (after.phase.kind !== before.phase.kind) {
    const phase = phaseAnnouncement(after.phase.kind, locale);
    if (phase) messages.push(phase);
  }

  const takeEnded = before.phase.kind !== "idle" && after.phase.kind === "idle";
  const seqAdvanced = after.outcomeSeq != null && after.outcomeSeq > (before.outcomeSeq ?? 0);
  if (after.lastOutcome && (takeEnded || seqAdvanced || outcomeKey(after) !== outcomeKey(before))) {
    if (needsSafetyCheck) deferredOutcome = true;
    else messages.push(outcomeSentence(describeOutcome(after.lastOutcome, after.draft !== null, false, locale, os)));
  }

  if (availabilityKey(after) !== availabilityKey(before)) {
    const availability = after.availability;
    if (availability.kind === "unavailable") {
      messages.push(fmt(m.unavailable, { reason: unavailableReasonText(availability.reason, locale, os) }));
    } else if (
      availability.kind === "ready" &&
      (before.availability.kind === "unavailable" || before.availability.kind === "connecting")
    ) {
      messages.push(m.ready);
    }
  }

  return { messages, deferredOutcome };
}

export function StateAnnouncer() {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const state = useUiState();
  const safety = useDraftSafety();
  const announce = useAnnounce();
  const previous = useRef<UiState | null>(null);
  // A no-text outcome waiting for the safety check, with the other messages
  // of the same change (spoken together so none replaces another).
  const [waiting, setWaiting] = useState<{ key: string; messages: string[] } | null>(null);
  const currentKey = safety.currentKey;

  useEffect(() => {
    const before = previous.current;
    previous.current = state;
    if (!before) return; // The initial state is shown, not announced.
    const change = describeChange(before, state, currentKey !== null, locale, platform.os);
    if (change.deferredOutcome && currentKey) setWaiting({ key: currentKey, messages: change.messages });
    else if (change.messages.length > 0) announce(announcement(change.messages.join(" ")));
  }, [state, currentKey, announce, locale, platform.os]);

  useEffect(() => {
    const checked = safety.checked;
    if (!waiting || checked.key !== waiting.key || checked.blocked === null) return;
    setWaiting(null);
    const messages = [...waiting.messages];
    if (state.lastOutcome) {
      messages.push(
        outcomeSentence(describeOutcome(state.lastOutcome, state.draft !== null, checked.blocked, locale, platform.os)),
      );
    }
    if (messages.length > 0) announce(announcement(messages.join(" ")));
  }, [waiting, safety, state, announce, locale, platform.os]);

  return null;
}
