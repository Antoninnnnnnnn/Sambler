// Lists of personal words (Dictionnaire) and voice shortcuts (Raccourcis
// vocaux), their conflicts, and a sentence tester through `preview_render`.

import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { useLocale, useMessages } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import { toCommandError, useBridge } from "../../ipc/bridge";
import type { CommandError, Expression, LexiconEntry, RuleKind, Settings } from "../../ipc/contract";
import { commandErrorText } from "../../labels/fr";
import { conflictSummary, conflictsFor } from "../../labels/rules";
import { usePlatformInfo } from "../../state/platform";
import { FieldError } from "../controls";
import { Glyph, ToneIcon, type GlyphName } from "../Icon";
import { Notice } from "../Notice";
import { ExpressionForm, LexiconForm } from "./RuleForms";
import type { RulesStore } from "./useRules";
import "./rules.css";

type Editing = { id: string | null } | null;

const keyFor = (kind: RuleKind, id: string) => `${kind}:${id}`;
const addKey = (kind: RuleKind) => `${kind}:add`;

/** Focus targets after the list re-rendered (closing a form, deleting a rule). */
function useFocusAfterRender() {
  const targets = useRef(new Map<string, HTMLElement | null>());
  const pending = useRef<string | null>(null);
  useEffect(() => {
    if (!pending.current) return;
    targets.current.get(pending.current)?.focus();
    pending.current = null;
  });
  return {
    register: (key: string) => (element: HTMLElement | null) => {
      targets.current.set(key, element);
    },
    request: (key: string) => {
      pending.current = key;
    },
  };
}

/** Load failure, unreadable rules and refused saves, shared by both screens. */
export function RulesStatus({ store }: { store: RulesStore }) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const t = useMessages(FEATURES).rules.status;
  if (store.loadError) {
    return (
      <Notice
        tone="error"
        title={t.loadErrorTitle}
        headingLevel={2}
        testId="rules-load-error"
        actions={
          <button type="button" className="btn btn--sm" onClick={store.load}>
            {t.retry}
          </button>
        }
      >
        <p>{t.loadErrorBody}</p>
      </Notice>
    );
  }
  const unsaved = store.conflicts.length > 0 || store.saveError !== null;
  return (
    <>
      {store.stored?.unreadable ? (
        <Notice tone="info" title={t.unreadableTitle} headingLevel={2} testId="rules-unreadable">
          <p>
            {platform.os === "macos"
              ? t.unreadableBodyMacos
              : platform.os === "linux"
                ? t.unreadableBodyLinux
                : t.unreadableBody}
          </p>
        </Notice>
      ) : null}
      {unsaved ? (
        <Notice
          tone="error"
          title={
            store.conflicts.length > 0
              ? conflictSummary(store.conflicts.length, locale)
              : t.saveErrorTitle
          }
          headingLevel={2}
          testId="rules-conflicts"
          actions={
            <button type="button" className="btn btn--sm" onClick={store.revert}>
              {t.revertButton}
            </button>
          }
        >
          <p>{t.unsavedBody}</p>
          {store.saveError ? <p>{commandErrorText(store.saveError, undefined, locale)}</p> : null}
        </Notice>
      ) : null}
    </>
  );
}

interface ListShellProps {
  title: string;
  addLabel: string;
  count: number;
  readOnly: boolean;
  adding: boolean;
  addRef: (element: HTMLElement | null) => void;
  onAdd: () => void;
  form: ReactNode;
  empty: { glyph: GlyphName; title: string; text: ReactNode };
  /** Visual column titles: what is matched, what is written, the switch. */
  columns: [string, string, string];
  children: ReactNode;
  testId: string;
  note?: ReactNode;
}

function ListShell({
  title,
  addLabel,
  count,
  readOnly,
  adding,
  addRef,
  onAdd,
  form,
  empty,
  columns,
  children,
  testId,
  note,
}: ListShellProps) {
  const headingId = useId();
  return (
    <section className="rules" aria-labelledby={headingId} data-testid={testId}>
      <div className="rules__header">
        <h2 id={headingId} className="section-title">
          {title}
          <span className="rules__count">{count}</span>
        </h2>
        {!readOnly && !adding ? (
          <button ref={addRef} type="button" className="btn btn--primary btn--sm" onClick={onAdd}>
            <Glyph name="add" />
            {addLabel}
          </button>
        ) : null}
      </div>
      {note}
      {adding ? <div className="rules__form">{form}</div> : null}
      {count === 0 && !adding ? (
        <div className="empty">
          <span className="empty__icon">
            <Glyph name={empty.glyph} />
          </span>
          <p className="empty__title">{empty.title}</p>
          <p className="hint">{empty.text}</p>
        </div>
      ) : null}
      {count > 0 ? (
        <div className={readOnly ? "rule-table rule-table--readonly" : "rule-table"}>
          {/* Column titles for the eye; each row says « devient » or names its parts. */}
          <div className="rule-table__head" aria-hidden="true">
            <span>{columns[0]}</span>
            <span />
            <span>{columns[1]}</span>
            {readOnly ? null : <span className="rule-table__state">{columns[2]}</span>}
          </div>
          <ul className="rule-list">{children}</ul>
        </div>
      ) : null}
    </section>
  );
}

export function LexiconList({ store, faithful }: { store: RulesStore; faithful: boolean }) {
  const t = useMessages(FEATURES).rules.lists.lexicon;
  const [editing, setEditing] = useState<Editing>(null);
  const focus = useFocusAfterRender();
  const entries = store.working?.lexicon ?? [];
  const readOnly = store.stored?.unreadable ?? false;
  const adding = editing !== null && editing.id === null;

  const close = (key: string) => {
    focus.request(key);
    setEditing(null);
  };

  const save = (entry: LexiconEntry, isNew: boolean) => {
    void store.commit(
      (rules) => ({
        ...rules,
        lexicon: isNew ? [...rules.lexicon, entry] : rules.lexicon.map((item) => (item.id === entry.id ? entry : item)),
      }),
      isNew ? t.addedAnnounce : t.savedAnnounce,
    );
    close(isNew ? addKey("lexicon") : keyFor("lexicon", entry.id));
  };

  return (
    <ListShell
      title={t.title}
      addLabel={t.addLabel}
      count={entries.length}
      readOnly={readOnly}
      adding={adding}
      addRef={focus.register(addKey("lexicon"))}
      onAdd={() => setEditing({ id: null })}
      testId="lexicon-section"
      note={
        faithful ? (
          <p className="rules-note rules-note--active" data-testid="faithful-note">
            <ToneIcon tone="warning" />
            {t.faithfulNote}
          </p>
        ) : null
      }
      form={<LexiconForm initial={null} onSubmit={(value) => save(value, true)} onCancel={() => close(addKey("lexicon"))} />}
      columns={[t.colHeard, t.colWritten, t.colActive]}
      empty={{
        glyph: "dictionary",
        title: t.emptyTitle,
        text: <>{t.emptyText}</>,
      }}
    >
      {entries.map((entry) =>
        editing?.id === entry.id ? (
          <li key={entry.id} className="rule rule--editing">
            <LexiconForm
              initial={entry}
              onSubmit={(value) => save(value, false)}
              onCancel={() => close(keyFor("lexicon", entry.id))}
            />
          </li>
        ) : (
          <RuleItem
            key={entry.id}
            kind="lexicon"
            entry={entry}
            store={store}
            readOnly={readOnly}
            editRef={focus.register(keyFor("lexicon", entry.id))}
            onEdit={() => setEditing({ id: entry.id })}
            onToggle={(enabled) =>
              void store.commit(
                (rules) => ({
                  ...rules,
                  lexicon: rules.lexicon.map((item) => (item.id === entry.id ? { ...item, enabled } : item)),
                }),
                enabled ? t.enabledAnnounce : t.disabledAnnounce,
              )
            }
            onDelete={() => {
              void store.commit(
                (rules) => ({ ...rules, lexicon: rules.lexicon.filter((item) => item.id !== entry.id) }),
                t.deletedAnnounce,
              );
              close(addKey("lexicon"));
            }}
          >
            <p className="rule__pair">
              <span className="rule__from">{entry.heard}</span>
              <Glyph name="arrow-right" className="rule__arrow" />
              <span className="visually-hidden">{t.becomesSr}</span>
              <span className="rule__target">
                <span className="rule__to">{entry.written}</span>{" "}
                <span className="rule__meta">
                  <span className={entry.enabled ? "rule__state" : "rule__state rule__state--off"}>
                    {entry.enabled ? t.stateActive : t.stateDisabled}
                  </span>
                  {entry.applyInFaithful ? <span className="chip">{t.faithfulChip}</span> : null}
                </span>
              </span>
            </p>
          </RuleItem>
        ),
      )}
    </ListShell>
  );
}

export function ExpressionList({ store, faithful }: { store: RulesStore; faithful: boolean }) {
  const { lists, status } = useMessages(FEATURES).rules;
  const t = lists.expression;
  const [editing, setEditing] = useState<Editing>(null);
  const focus = useFocusAfterRender();
  const entries = store.working?.expressions ?? [];
  const readOnly = store.stored?.unreadable ?? false;
  const adding = editing !== null && editing.id === null;

  const close = (key: string) => {
    focus.request(key);
    setEditing(null);
  };

  const save = (expression: Expression, isNew: boolean) => {
    void store.commit(
      (rules) => ({
        ...rules,
        expressions: isNew
          ? [...rules.expressions, expression]
          : rules.expressions.map((item) => (item.id === expression.id ? expression : item)),
      }),
      isNew ? t.addedAnnounce : t.savedAnnounce,
    );
    close(isNew ? addKey("expression") : keyFor("expression", expression.id));
  };

  return (
    <ListShell
      title={t.title}
      addLabel={t.addLabel}
      count={entries.length}
      readOnly={readOnly}
      adding={adding}
      addRef={focus.register(addKey("expression"))}
      onAdd={() => setEditing({ id: null })}
      testId="expression-section"
      note={
        <p className={faithful ? "rules-note rules-note--active" : "rules-note"} data-testid="faithful-note">
          <ToneIcon tone={faithful ? "warning" : "info"} />
          {faithful ? t.faithfulNoteActive : t.faithfulNoteInactive}
        </p>
      }
      form={
        <ExpressionForm
          initial={null}
          onSubmit={(value) => save(value, true)}
          onCancel={() => close(addKey("expression"))}
        />
      }
      columns={[t.colTrigger, t.colText, t.colActive]}
      empty={{
        glyph: "shortcuts",
        title: t.emptyTitle,
        text: <>{t.emptyText}</>,
      }}
    >
      {entries.map((expression) =>
        editing?.id === expression.id ? (
          <li key={expression.id} className="rule rule--editing">
            <ExpressionForm
              initial={expression}
              onSubmit={(value) => save(value, false)}
              onCancel={() => close(keyFor("expression", expression.id))}
            />
          </li>
        ) : (
          <RuleItem
            key={expression.id}
            kind="expression"
            entry={expression}
            store={store}
            readOnly={readOnly}
            editRef={focus.register(keyFor("expression", expression.id))}
            onEdit={() => setEditing({ id: expression.id })}
            onToggle={(enabled) =>
              void store.commit(
                (rules) => ({
                  ...rules,
                  expressions: rules.expressions.map((item) => (item.id === expression.id ? { ...item, enabled } : item)),
                }),
                enabled ? t.enabledAnnounce : t.disabledAnnounce,
              )
            }
            onDelete={() => {
              void store.commit(
                (rules) => ({ ...rules, expressions: rules.expressions.filter((item) => item.id !== expression.id) }),
                t.deletedAnnounce,
              );
              close(addKey("expression"));
            }}
          >
            <p className="rule__trigger">
              <Glyph name="mic" className="rule__voice" />
              <span className="visually-hidden">{t.triggerSr}</span>
              {status.quoteOpen}
              {expression.trigger}
              {status.quoteClose}
            </p>
            <Glyph name="arrow-right" className="rule__arrow" />
            <p className="rule__payload">
              <span className="visually-hidden">{t.payloadSr}</span>
              {expression.text}
            </p>
            <p className="rule__meta">
              <span className={expression.enabled ? "rule__state" : "rule__state rule__state--off"}>
                {expression.enabled ? t.stateActive : t.stateDisabled}
              </span>
            </p>
          </RuleItem>
        ),
      )}
    </ListShell>
  );
}

interface RuleItemProps {
  kind: RuleKind;
  entry: LexiconEntry | Expression;
  store: RulesStore;
  readOnly: boolean;
  editRef: (element: HTMLElement | null) => void;
  onEdit: () => void;
  onToggle: (enabled: boolean) => void;
  onDelete: () => void;
  children: ReactNode;
}

function RuleItem({ kind, entry, store, readOnly, editRef, onEdit, onToggle, onDelete, children }: RuleItemProps) {
  const locale = useLocale();
  const { lists, status } = useMessages(FEATURES).rules;
  const id = useId();
  const name = kind === "lexicon" ? (entry as LexiconEntry).heard : (entry as Expression).trigger;
  const quotedName = `${status.quoteOpen}${name}${status.quoteClose}`;
  const messages = conflictsFor({ kind, id: entry.id }, store.conflicts, store.describe, locale);
  const togglePrefix = kind === "lexicon" ? lists.lexicon.toggleAriaPrefix : lists.expression.toggleAriaPrefix;
  return (
    <li
      className={[
        "rule",
        `rule--${kind}`,
        messages.length > 0 ? "rule--conflict" : entry.enabled ? "" : "rule--disabled",
        readOnly ? "rule--readonly" : "",
      ]
        .filter(Boolean)
        .join(" ")}
      data-testid={`rule-${kind}`}
      data-rule-id={entry.id}
    >
      <div className="rule__body">
        {children}
        {messages.length > 0 ? (
          <ul className="rule__conflicts" aria-label={lists.conflictsAria}>
            {messages.map((message) => (
              <li key={message}>
                <FieldError>{message}</FieldError>
              </li>
            ))}
          </ul>
        ) : null}
      </div>
      {!readOnly ? (
        <div className="rule__end">
          <span className="switch switch--sm rule__toggle">
            <input
              id={`${id}-enabled`}
              type="checkbox"
              role="switch"
              checked={entry.enabled}
              onChange={(event) => onToggle(event.currentTarget.checked)}
              aria-label={`${togglePrefix}${quotedName}`}
            />
            <span className="switch__track" aria-hidden="true">
              <span className="switch__thumb">
                <svg viewBox="0 0 12 12" width="12" height="12" focusable="false">
                  <path d="M3 6.2l2 2 4-4.4" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              </span>
            </span>
          </span>
          <div className="rule__actions">
            <button
              ref={editRef}
              type="button"
              className="btn btn--sm btn--ghost rule__edit"
              title={lists.edit}
              onClick={onEdit}
            >
              <Glyph name="edit" />
              <span className="btn__label">{lists.edit}</span>
              <span className="visually-hidden"> {quotedName}</span>
            </button>
            <button
              type="button"
              className="btn btn--sm btn--ghost rule__delete"
              title={lists.delete}
              onClick={onDelete}
            >
              <Glyph name="trash" />
              <span className="btn__label">{lists.delete}</span>
              <span className="visually-hidden"> {quotedName}</span>
            </button>
          </div>
        </div>
      ) : null}
    </li>
  );
}

/** Try a typed sentence with `preview_render`, saved rules and current settings. */
export function TryRules({ settings, placeholder }: { settings: Settings; placeholder?: string }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).rules.tryRules;
  const bridge = useBridge();
  const [sample, setSample] = useState("");
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<CommandError | null>(null);
  const id = useId();

  const run = async (event: FormEvent) => {
    event.preventDefault();
    setError(null);
    setResult(null);
    if (!sample.trim()) return;
    try {
      setResult(await bridge.invoke("preview_render", { sample, settings }));
    } catch (raw) {
      setError(toCommandError(raw));
    }
  };

  return (
    <section className="card try" aria-labelledby={`${id}-title`}>
      <div className="card__titles">
        <h2 id={`${id}-title`} className="card__title">
          {t.title}
        </h2>
        <p id={`${id}-hint`} className="card__desc">
          {t.desc}
        </p>
      </div>
      <form className="try__form" onSubmit={(event) => void run(event)}>
        <label htmlFor={`${id}-sample`} className="field__label">
          {t.sampleLabel}
        </label>
        <div className="try__row">
          <input
            id={`${id}-sample`}
            className="input"
            value={sample}
            dir="auto"
            maxLength={500}
            placeholder={placeholder}
            onChange={(event) => setSample(event.currentTarget.value)}
            autoComplete="off"
            spellCheck={false}
            aria-describedby={`${id}-hint`}
          />
          <button type="submit" className="btn">
            {t.submit}
          </button>
        </div>
      </form>
      {result !== null ? (
        <div className="try__result" data-testid="rules-try-result">
          <p className="try__result-label">{t.resultLabel}</p>
          <p className="try__result-text" dir="auto">
            {result}
          </p>
        </div>
      ) : null}
      {error ? <FieldError>{commandErrorText(error, t.errorFallback, locale)}</FieldError> : null}
    </section>
  );
}
