// Dictation into the open note: the « Dicter dans la note » button, or the
// global shortcut while the note's field has the focus (the take then goes to
// Sambler). When the take ends with a new recent result, its text goes in at
// the cursor and the note is saved; the result then leaves « Récents ».
//
// The dictated text only passes through here on its way into the note: it is
// never announced, logged or kept outside the note's own state.

import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { announcement, useAnnounce } from "../../a11y/announcer";
import { fmt, useLocale, type Locale } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import { toCommandError, useBridge } from "../../ipc/bridge";
import type { PhaseKind, PlatformOs, TakeId, UiState } from "../../ipc/contract";
import {
  commandErrorText,
  describeOutcome,
  isMicAccessDenied,
  micErrorText,
  unavailableReasonText,
  type Tone,
} from "../../labels/fr";
import { useUiCommands } from "../../state/commands";
import { usePlatformInfo } from "../../state/platform";
import { useUiState } from "../../state/ui";
import { dictatedText } from "./insertText";
import { untranscribedMark } from "./labels";

export type ActivePhase = Exclude<PhaseKind, "idle">;

export type DictationView =
  | { kind: "off" }
  | { kind: "active"; phase: ActivePhase; take: TakeId | null }
  /** The take ended: its text is being read and inserted. */
  | { kind: "inserting" };

export interface DictationNotice {
  tone: Tone;
  title: string;
  detail?: string;
}

/** Why the button cannot start a take right now, and what helps. */
export interface DictationBlock {
  reason: string;
  action: "enable" | "access" | "retry" | null;
}

interface Armed {
  /** The note the text is for. */
  noteKey: string;
  take: TakeId | null;
  /** The take was seen running (the button's command may answer after the first event). */
  active: boolean;
}

export function dictationBlock(
  state: UiState,
  ours: boolean,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): DictationBlock | null {
  const t = FEATURES[locale].carnet.dictation;
  if (state.phase.kind !== "idle" && !ours) {
    return { reason: t.blockOtherTake, action: null };
  }
  const availability = state.availability;
  switch (availability.kind) {
    case "ready":
    case "connecting":
      return null;
    case "needs-consent":
      return { reason: t.blockNeedsConsent, action: "enable" };
    case "needs-access":
      return { reason: t.blockNeedsAccess, action: "access" };
    case "unavailable":
      return { reason: `${t.blockUnavailablePrefix}${unavailableReasonText(availability.reason, locale, os)}`, action: "retry" };
  }
}

interface Options {
  /** Key of the open note (null: no note open). */
  noteKey: string | null;
  field: RefObject<HTMLTextAreaElement | null>;
  /** Put the text at the field's cursor and save; resolves true once stored. */
  insert: (text: string) => Promise<boolean>;
}

export interface NoteDictation {
  view: DictationView;
  notice: DictationNotice | null;
  /** A dictation was just inserted (short visual confirmation). */
  inserted: boolean;
  block: DictationBlock | null;
  start: () => Promise<void>;
  finish: () => void;
  cancel: () => void;
  dismissNotice: () => void;
}

export function useNoteDictation({ noteKey, field, insert }: Options): NoteDictation {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const t = FEATURES[locale].carnet.dictation;
  const bridge = useBridge();
  const state = useUiState();
  const commands = useUiCommands();
  const announce = useAnnounce();
  const armed = useRef<Armed | null>(null);
  const previous = useRef<UiState>(state);
  const noteKeyRef = useRef(noteKey);
  const insertRef = useRef(insert);
  const [view, setView] = useState<DictationView>({ kind: "off" });
  const [notice, setNotice] = useState<DictationNotice | null>(null);
  const [inserted, setInserted] = useState(false);
  const insertedTimer = useRef<number | undefined>(undefined);

  useEffect(() => {
    noteKeyRef.current = noteKey;
    insertRef.current = insert;
  });

  useEffect(() => () => window.clearTimeout(insertedTimer.current), []);

  const flashInserted = useCallback(() => {
    setInserted(true);
    window.clearTimeout(insertedTimer.current);
    insertedTimer.current = window.setTimeout(() => setInserted(false), 4000);
  }, []);

  /** The take ended: read its result and put it in the note. */
  const complete = useCallback(
    async (take: Armed, ended: UiState) => {
      const outcome = ended.lastOutcome;
      if (take.noteKey !== noteKeyRef.current) {
        setView({ kind: "off" });
        if (outcome?.kind === "kept-in-sambler") {
          setNotice({
            tone: "info",
            title: t.keptInRecentsTitle,
            detail: t.keptInRecentsDetail,
          });
        }
        return;
      }
      const recovered =
        outcome?.kind === "kept-in-sambler" ||
        outcome?.kind === "inserted-partially" ||
        (outcome?.kind === "interrupted" && outcome.recovered);
      if (!outcome || !recovered) {
        setView({ kind: "off" });
        if (outcome?.kind === "cancelled") {
          setNotice({ tone: "info", title: t.cancelledTitle, detail: t.cancelledDetail });
        } else if (outcome) {
          const described = describeOutcome(outcome, false, false, locale, platform.os);
          setNotice({ tone: described.tone, title: described.title, detail: described.detail });
        }
        return;
      }

      setView({ kind: "inserting" });
      try {
        const views = await bridge.invoke("get_recent_drafts");
        const result =
          take.take !== null ? views.find((each) => each.meta.take === take.take) : views[0];
        const dictated = result ? dictatedText(result, locale) : null;
        if (!result || !dictated || !dictated.text.trim()) {
          setNotice({ tone: "info", title: t.noTextTitle, detail: t.noTextDetail });
          return;
        }
        if (take.noteKey !== noteKeyRef.current) {
          setNotice({
            tone: "info",
            title: t.keptInRecentsTitle,
            detail: t.keptInRecentsDetail,
          });
          return;
        }
        const stored = await insertRef.current(dictated.text);
        if (!stored) {
          setNotice({
            tone: "warning",
            title: t.notSavedTitle,
            detail: t.notSavedDetail,
          });
          announce(announcement(t.notSavedAnnounce));
          return;
        }
        flashInserted();
        if (dictated.gaps) {
          setNotice({
            tone: "warning",
            title: t.gapsTitle,
            detail: fmt(t.gapsDetail, { mark: untranscribedMark(locale) }),
          });
          announce(announcement(t.gapsAnnounce));
        } else {
          setNotice(null);
          announce(announcement(t.insertedAnnounce));
        }
        // The text is now in the note: it no longer needs to wait in Récents.
        void commands.clearDraft(result.meta.take).catch(() => undefined);
      } catch {
        setNotice({
          tone: "error",
          title: t.readFailedTitle,
          detail: t.readFailedDetail,
        });
      } finally {
        setView({ kind: "off" });
      }
    },
    [announce, bridge, commands, flashInserted, locale, platform.os, t],
  );

  // Follow the takes: the ones this note started, and the global shortcut
  // pressed while the note's field has the focus.
  useEffect(() => {
    const before = previous.current;
    previous.current = state;
    const phase = state.phase.kind;
    let current = armed.current;

    if (
      !current &&
      before.phase.kind === "idle" &&
      phase !== "idle" &&
      state.destination !== "field" &&
      noteKeyRef.current !== null &&
      field.current !== null &&
      document.activeElement === field.current &&
      document.hasFocus()
    ) {
      current = { noteKey: noteKeyRef.current, take: state.take, active: false };
      armed.current = current;
      setNotice(null);
    }
    if (!current) return;

    if (phase !== "idle") {
      // A take that goes to another application is not for the note.
      if (state.destination === "field") {
        armed.current = null;
        setView({ kind: "off" });
        return;
      }
      current.active = true;
      if (current.take === null) current.take = state.take;
      setView({ kind: "active", phase, take: current.take });
      return;
    }
    if (!current.active) return;
    armed.current = null;
    void complete(current, state);
  }, [state, field, complete]);

  const start = useCallback(async () => {
    const key = noteKeyRef.current;
    if (armed.current || key === null) return;
    setNotice(null);
    armed.current = { noteKey: key, take: null, active: false };
    try {
      const next = await commands.dictateInSambler();
      const current = armed.current;
      if (!current || current.active) return;
      if (next.phase.kind !== "idle" && next.take !== null) {
        current.active = true;
        current.take = next.take;
        setView({ kind: "active", phase: next.phase.kind, take: next.take });
        return;
      }
      armed.current = null;
      setView({ kind: "off" });
      if (next.lastOutcome?.kind === "refused") {
        const described = describeOutcome(next.lastOutcome, false, false, locale, platform.os);
        setNotice({ tone: described.tone, title: described.title, detail: described.detail });
      } else {
        const block = dictationBlock(next, false, locale, platform.os);
        setNotice({ tone: "info", title: t.startFailedTitle, detail: block?.reason });
      }
    } catch (raw) {
      armed.current = null;
      setView({ kind: "off" });
      const error = toCommandError(raw);
      const detail = isMicAccessDenied(error)
        ? micErrorText({ kind: "access-denied" }, locale, platform.os)
        : commandErrorText(error, undefined, locale);
      setNotice({ tone: "error", title: t.startFailedTitle, detail });
    }
  }, [commands, locale, platform.os, t]);

  const take = view.kind === "active" ? view.take : null;

  const finish = useCallback(() => {
    if (take !== null) void commands.finishTake(take).catch(() => undefined);
  }, [commands, take]);

  const cancel = useCallback(() => {
    if (take !== null) void commands.cancelTake(take).catch(() => undefined);
  }, [commands, take]);

  const ours = view.kind !== "off";
  return {
    view,
    notice,
    inserted,
    block: dictationBlock(state, ours, locale, platform.os),
    start,
    finish,
    cancel,
    dismissNotice: () => setNotice(null),
  };
}
