// The open note: its text in a plain field, saved automatically, with
// « Dicter dans la note », « Copier » and « Supprimer » (confirmed in place).
// While a take for this note runs, the theme's aurora lives around the plate
// (`data-voice`, `--voix` follows the voice level) and the text arrives at
// the cursor when the take ends.

import { useEffect, useId, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { announcement, useAnnounce } from "../../a11y/announcer";
import { fmt, useLocale, useMessages } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import { toCommandError, useBridge } from "../../ipc/bridge";
import { EVENT_LEVEL } from "../../ipc/contract";
import { listenShared } from "../../ipc/shared";
import { clipboardErrorText, commandErrorText, phaseLabels } from "../../labels/fr";
import { textLang } from "../../labels/history";
import { formatClock } from "../../lib/time";
import { prefersReducedMotion, speechLevel } from "../../lib/waveform";
import { useUiCommands } from "../../state/commands";
import { useNavigation } from "../../state/navigation";
import type { NoteEditor as NoteEditorStore, SaveStatus } from "../../state/notes";
import { usePlatformInfo } from "../../state/platform";
import { useSettings } from "../../state/settings";
import { useUiState } from "../../state/ui";
import { FieldError, Keys } from "../controls";
import { Glyph, StatusIcon, ToneIcon } from "../Icon";
import { Waveform } from "../Waveform";
import {
  countWords,
  editedText,
  isUnsupported,
  longDate,
  titleOf,
  unsupportedNotesText,
  wordsText,
} from "./labels";
import type { ActivePhase, DictationBlock, DictationNotice, NoteDictation } from "./useNoteDictation";
import "./carnet.css";

export const NOTE_MAX_CHARS = 200_000;

interface Props {
  editor: NoteEditorStore;
  /** Owned by the Carnet, so that a take outlives a change of note. */
  dictation: NoteDictation;
  field: RefObject<HTMLTextAreaElement | null>;
  now: number;
  /** Small windows: back to the list of notes. */
  onBack: () => void;
  /** The note was deleted (its id, null for a new note never saved). */
  onDeleted: (id: string | null) => void;
}

/** Eases `--voix` (0..1) on the plate toward the voice level while listening. */
function useVoiceLevel(target: RefObject<HTMLElement | null>, listening: boolean) {
  const bridge = useBridge();
  useEffect(() => {
    const element = target.current;
    if (!element || !listening || prefersReducedMotion()) return;
    let wanted = 0;
    let shown = 0;
    let frame = 0;
    const tick = () => {
      frame = 0;
      shown += (wanted - shown) * (wanted > shown ? 0.35 : 0.12);
      if (Math.abs(wanted - shown) < 0.004) shown = wanted;
      element.style.setProperty("--voix", shown.toFixed(3));
      if (shown !== wanted) frame = window.requestAnimationFrame(tick);
    };
    const stop = listenShared(bridge, EVENT_LEVEL, (level) => {
      if (document.visibilityState === "hidden") return;
      wanted = speechLevel(level);
      if (typeof window.requestAnimationFrame !== "function") {
        element.style.setProperty("--voix", wanted.toFixed(3));
      } else if (!frame) {
        frame = window.requestAnimationFrame(tick);
      }
    });
    return () => {
      stop();
      if (frame) window.cancelAnimationFrame(frame);
      element.style.removeProperty("--voix");
    };
  }, [bridge, listening, target]);
}

export function NoteEditor({ editor, dictation, field, now, onBack, onDeleted }: Props) {
  const note = editor.note!;
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const t = useMessages(FEATURES).carnet.editor;
  const bridge = useBridge();
  const announce = useAnnounce();
  const { settings } = useSettings();
  const plate = useRef<HTMLElement>(null);
  const ids = { title: useId(), field: useId(), hint: useId(), block: useId(), confirm: useId(), count: useId() };
  const [asking, setAsking] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [copy, setCopy] = useState<"idle" | "done" | "failed">("idle");
  const [copyError, setCopyError] = useState<string | null>(null);
  const copyTimer = useRef<number | undefined>(undefined);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const confirmButton = useRef<HTMLButtonElement>(null);
  const returnToDelete = useRef(false);

  useEffect(() => () => window.clearTimeout(copyTimer.current), []);

  const voice = dictation.view.kind === "active" ? dictation.view.phase : null;
  useVoiceLevel(plate, voice === "listening");

  // A failed save is spoken once (the message itself is localized and text-free).
  const failed = note.status.kind === "error";
  useEffect(() => {
    if (failed) announce(announcement(t.saveFailedAnnounce));
  }, [failed, announce, t.saveFailedAnnounce]);

  useEffect(() => {
    if (asking) confirmButton.current?.focus();
    else if (returnToDelete.current) {
      returnToDelete.current = false;
      deleteButton.current?.focus();
    }
  }, [asking]);

  // Copied natively from the stored note, through the same private clipboard
  // path as Récents (excluded from Win+V history), after saving the text shown.
  const runCopy = async () => {
    window.clearTimeout(copyTimer.current);
    const notSaved = t.copyNotSaved;
    let error: string | null = null;
    if (note.text.trim().length === 0) {
      error = t.copyEmpty;
    } else if (!(await editor.flush())) {
      error = notSaved;
    } else {
      const id = editor.storedId();
      if (id === null) {
        error = notSaved;
      } else {
        try {
          await bridge.invoke("copy_note", { id });
        } catch (raw) {
          error = clipboardErrorText(toCommandError(raw), locale, platform.os);
        }
      }
    }
    setCopyError(error);
    setCopy(error ? "failed" : "done");
    announce(announcement(error ? t.copyFailedAnnounce : t.copySuccessAnnounce));
    if (!error) copyTimer.current = window.setTimeout(() => setCopy("idle"), 3000);
  };

  const runDelete = async () => {
    setDeleteError(null);
    const id = note.id;
    const result = await editor.remove();
    if (!result.ok) {
      setDeleteError(commandErrorText(result.error, t.deleteErrorFallback, locale));
      return;
    }
    announce(announcement(t.deleteSuccessAnnounce));
    onDeleted(id);
  };

  const onFieldKey = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    // Ctrl+S: save now rather than after the delay.
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "s") {
      event.preventDefault();
      void editor.flush();
    }
  };

  const onPlateKey = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Escape" || event.defaultPrevented) return;
    if (!(settings?.cancelWithEscape ?? true)) return;
    if (dictation.view.kind === "active") {
      event.preventDefault();
      dictation.cancel();
    }
  };

  const text = note.text;
  const title = titleOf(text);
  const words = countWords(text);
  const meta = note.meta;
  const isNew = note.id === null;
  const listening = voice === "listening";
  const block = dictation.view.kind === "off" ? dictation.block : null;

  return (
    <section
      ref={plate}
      className="note-editor"
      aria-labelledby={ids.title}
      data-voice={voice ?? undefined}
      data-testid="note-editor"
      onKeyDown={onPlateKey}
    >
      <span className="note-editor__aura" aria-hidden="true" />
      <h2 id={ids.title} className="visually-hidden">
        {isNew && !title ? t.newNote : title || t.untitled}
      </h2>

      <div className="note-editor__bar">
        <button type="button" className="btn btn--ghost btn--sm note-editor__back" onClick={onBack}>
          <Glyph name="chevron-down" className="note-editor__back-icon" />
          {t.allNotes}
        </button>
        <DictateButton dictation={dictation} describedBy={block ? ids.block : ids.hint} />
        <span className="note-editor__spacer" />
        {dictation.inserted && note.status.kind !== "error" ? (
          <p className="note-save note-save--inserted" data-testid="dictation-inserted">
            <Glyph name="check" />
            {t.dictationInserted}
          </p>
        ) : (
          <SaveState status={note.status} />
        )}
        <div className="note-editor__tools">
          <button
            type="button"
            className="btn btn--ghost btn--sm"
            onClick={() => void runCopy()}
            aria-disabled={text.length === 0 || undefined}
          >
            <Glyph name={copy === "done" ? "check" : "copy"} />
            <span className="btn__label">{copy === "done" ? t.copied : t.copy}</span>
            <span className="visually-hidden">{t.copySrSuffix}</span>
          </button>
          {asking ? null : (
            <button
              ref={deleteButton}
              type="button"
              className="btn btn--ghost btn--sm note-editor__delete"
              onClick={() => {
                setDeleteError(null);
                setAsking(true);
              }}
            >
              <Glyph name="trash" />
              <span className="btn__label">{t.delete}</span>
              <span className="visually-hidden">{t.deleteSrSuffix}</span>
            </button>
          )}
        </div>
      </div>

      {block ? <BlockReason id={ids.block} block={block} /> : null}

      {asking ? (
        <div
          className="confirm note-editor__confirm"
          role="group"
          aria-labelledby={ids.confirm}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              returnToDelete.current = true;
              setAsking(false);
            }
          }}
        >
          <p id={ids.confirm} className="confirm__question">
            {t.confirmDeleteQuestion}
          </p>
          <p className="hint">{t.confirmDeleteHint}</p>
          <div className="btn-row">
            <button ref={confirmButton} type="button" className="btn btn--danger btn--sm" onClick={() => void runDelete()}>
              {t.confirmDeleteButton}
            </button>
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => {
                returnToDelete.current = true;
                setAsking(false);
              }}
            >
              {t.cancel}
            </button>
          </div>
          {deleteError ? <FieldError>{deleteError}</FieldError> : null}
        </div>
      ) : null}

      {note.status.kind === "error" ? (
        <div className="note-editor__save-error" data-testid="save-error">
          <FieldError>
            {isUnsupported(note.status.error)
              ? unsupportedNotesText(locale)
              : commandErrorText(note.status.error, t.saveFailedFallback, locale)}{" "}
            {t.saveFailedKeepText}
          </FieldError>
          <button type="button" className="btn btn--sm" onClick={() => void editor.flush()}>
            {t.retry}
          </button>
        </div>
      ) : null}

      {copy === "failed" ? (
        <FieldError>{copyError}</FieldError>
      ) : null}

      {dictation.view.kind === "active" ? (
        <LiveStrip phase={dictation.view.phase} listening={listening} dictation={dictation} />
      ) : dictation.view.kind === "inserting" ? (
        <p className="note-dictation note-dictation--quiet" data-testid="note-dictation">
          <StatusIcon shape="finalizing" className="note-dictation__icon" />
          <span>{t.insertingDictation}</span>
        </p>
      ) : null}

      {dictation.notice ? <DictationNoticeView notice={dictation.notice} onClose={dictation.dismissNotice} /> : null}

      <label htmlFor={ids.field} className="visually-hidden">
        {t.fieldLabel}
      </label>
      <textarea
        ref={field}
        id={ids.field}
        className="note-editor__field"
        value={text}
        lang={textLang(settings?.language ?? "french")}
        dir="auto"
        spellCheck
        maxLength={NOTE_MAX_CHARS}
        readOnly={dictation.view.kind !== "off"}
        placeholder={t.fieldPlaceholder}
        aria-describedby={ids.hint}
        onChange={(event) => editor.setText(event.currentTarget.value)}
        onKeyDown={onFieldKey}
        data-testid="note-field"
      />

      <div className="note-editor__foot">
        <p className="note-editor__meta">
          {meta ? (
            <>
              <time dateTime={new Date(meta.updatedAt).toISOString()} title={longDate(meta.updatedAt, locale)}>
                {editedText(meta.updatedAt, now, locale)}
              </time>
              <span aria-hidden="true"> · </span>
            </>
          ) : null}
          <span>{wordsText(words, locale)}</span>
          {text.length > NOTE_MAX_CHARS * 0.9 ? (
            <span id={ids.count}>
              <span aria-hidden="true"> · </span>
              {fmt(t.charCount, { count: text.length.toLocaleString(locale === "en" ? "en-US" : "fr-FR") })}
            </span>
          ) : null}
        </p>
        <p id={ids.hint} className="note-editor__hint">
          <ShortcutTip />
        </p>
      </div>
    </section>
  );
}

/** Why a dictation did not reach the note, or what to check. */
export function DictationNoticeView({ notice, onClose }: { notice: DictationNotice; onClose: () => void }) {
  const t = useMessages(FEATURES).carnet.editor;
  return (
    <div className={`note-notice note-notice--${notice.tone}`} data-testid="dictation-notice">
      <ToneIcon tone={notice.tone} />
      <p className="note-notice__text">
        <strong>{notice.title}</strong>
        {notice.detail ? <> {notice.detail}</> : null}
      </p>
      <button type="button" className="btn btn--ghost btn--sm" onClick={onClose}>
        {t.closeNotice}
        <span className="visually-hidden">{t.closeNoticeSrSuffix}</span>
      </button>
    </div>
  );
}

function ShortcutTip() {
  const t = useMessages(FEATURES).carnet.editor;
  const state = useUiState();
  switch (state.gesture) {
    case "hold":
      return (
        <>
          {t.shortcutHoldBefore}
          <Keys shortcut={state.shortcut} />
          {t.shortcutHoldAfter}
        </>
      );
    case "smart":
      return (
        <>
          {t.shortcutSmartBefore}
          <Keys shortcut={state.shortcut} />
          {t.shortcutSmartAfter}
        </>
      );
    case "toggle":
      return (
        <>
          {t.shortcutToggleBefore}
          <Keys shortcut={state.shortcut} />
          {t.shortcutToggleAfter}
        </>
      );
  }
}

function DictateButton({ dictation, describedBy }: { dictation: NoteDictation; describedBy: string }) {
  const t = useMessages(FEATURES).carnet.editor;
  const block = dictation.view.kind === "off" ? dictation.block : null;
  const busy = dictation.view.kind !== "off";
  return (
    <button
      type="button"
      className="btn btn--soft btn--sm note-editor__dictate-btn"
      aria-disabled={block !== null || busy || undefined}
      aria-describedby={describedBy}
      onClick={() => {
        if (block === null && !busy) void dictation.start();
      }}
    >
      <Glyph name="mic" />
      {t.dictateButton}
    </button>
  );
}

/** Dictation cannot start now: why, and the way out when there is one. */
function BlockReason({ id, block }: { id: string; block: DictationBlock }) {
  const t = useMessages(FEATURES).carnet.editor;
  const { openFirstRun, go } = useNavigation();
  const commands = useUiCommands();
  return (
    <p className="note-editor__block" data-testid="dictation-block">
      <ToneIcon tone="info" />
      <span id={id}>{block.reason}</span>
      {block.action ? (
        <button
          type="button"
          className="link-btn"
          onClick={() => {
            if (block.action === "enable") openFirstRun("consent");
            else if (block.action === "access") go("settings", "access");
            else void commands.retryConnection().catch(() => undefined);
          }}
        >
          {block.action === "enable" ? t.actionEnable : block.action === "access" ? t.actionAccess : t.actionRetry}
        </button>
      ) : null}
    </p>
  );
}

function SaveState({ status }: { status: SaveStatus }) {
  const t = useMessages(FEATURES).carnet.editor;
  switch (status.kind) {
    case "new":
      return (
        <p className="note-save note-save--new" data-testid="save-state">
          {t.saveNew}
        </p>
      );
    case "pending":
      return (
        <p className="note-save note-save--pending" data-testid="save-state">
          {t.savePending}
        </p>
      );
    case "saving":
      return (
        <p className="note-save note-save--saving" data-testid="save-state">
          {t.saveSaving}
        </p>
      );
    case "clean":
    case "saved":
      return (
        <p className="note-save note-save--saved" data-testid="save-state">
          <Glyph name="check" />
          {t.saveSaved}
        </p>
      );
    case "error":
      return (
        <p className="note-save note-save--error" data-testid="save-state">
          <ToneIcon tone="error" />
          {t.saveError}
        </p>
      );
  }
}

function LiveStrip({ phase, listening, dictation }: { phase: ActivePhase; listening: boolean; dictation: NoteDictation }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).carnet.editor;
  const phases = phaseLabels(locale);
  const state = useUiState();
  const { settings } = useSettings();
  const escapeCancels = settings?.cancelWithEscape ?? true;
  const startedAtMs = state.listeningStartedAtMs;
  const listeningMs = state.listeningMs;
  const [start, setStart] = useState(() => startedAtMs ?? Date.now() - (listeningMs ?? 0));
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!listening) return;
    setStart(startedAtMs ?? Date.now() - (listeningMs ?? 0));
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => window.clearInterval(timer);
  }, [listening, startedAtMs, listeningMs]);

  return (
    <div className="note-dictation" data-phase={phase} data-testid="note-dictation">
      <span className="note-dictation__badge">
        <StatusIcon shape={phase} />
      </span>
      <div className="note-dictation__text">
        <p className="note-dictation__label">
          {phases[phase]}
          {listening ? (
            <span className="note-dictation__clock">
              <span className="visually-hidden">{t.liveDurationSr}</span> {formatClock(now - start)}
            </span>
          ) : null}
        </p>
        <p className="note-dictation__hint">
          {phase === "listening"
            ? t.liveHintListening
            : phase === "finalizing"
              ? t.liveHintFinalizing
              : t.liveHintPreparing}
        </p>
      </div>
      {listening ? (
        <div className="note-dictation__wave">
          <Waveform event={EVENT_LEVEL} active bars={19} />
        </div>
      ) : (
        <span className="note-dictation__dots" aria-hidden="true">
          <span />
          <span />
          <span />
        </span>
      )}
      <div className="btn-row note-dictation__actions">
        {phase !== "finalizing" ? (
          <button type="button" className="btn btn--primary btn--sm" onClick={dictation.finish}>
            <Glyph name="stop" />
            {t.liveFinish}
          </button>
        ) : null}
        <button type="button" className="btn btn--sm" onClick={dictation.cancel}>
          {t.liveCancel}
        </button>
      </div>
      {escapeCancels ? (
        <p className="note-dictation__note">
          <Keys shortcut="Escape" />
          {t.liveEscapeNoteAfter}
        </p>
      ) : null}
    </div>
  );
}
