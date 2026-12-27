// Historique: optional, off by default. Only this view asks for history text
// (`get_history`), keeps it in component state and shows it as plain text,
// grouped by day. Announcements are fixed French copy and counts, never entry
// or search text.

import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { Card, ChoiceGroup, ConfirmButton, FieldError, Switch } from "../components/controls";
import { Glyph } from "../components/Icon";
import { Notice } from "../components/Notice";
import { fmt, useLocale, useMessages } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { toCommandError, useBridge } from "../ipc/bridge";
import type { CommandError, HistoryEntry, HistoryStatus } from "../ipc/contract";
import { clipboardErrorText, commandErrorText, settingSaveErrorText } from "../labels/fr";
import {
  dayCountText,
  daysLabel,
  entryCountText,
  entryMeta,
  formatEntryDate,
  formatEntryTime,
  formatExpiry,
  groupByDay,
  HISTORY_DAY_CHOICES,
  resultCountText,
  textLang,
  wordCount,
  wordsText,
} from "../labels/history";
import { usePlatformInfo } from "../state/platform";
import { useSettings } from "../state/settings";
import { useUiState } from "../state/ui";
import { useAction } from "../state/useAction";
import { ScreenHeader } from "./ScreenHeader";
import "./HistoryScreen.css";

export const HISTORY_PAGE_SIZE = 50;

export function HistoryScreen() {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const linux = platform.os === "linux";
  const macos = platform.os === "macos";
  const m = useMessages(SCREENS);
  const bridge = useBridge();
  const announce = useAnnounce();
  const { settings, update, applyLocal, errors } = useSettings();
  const ui = useUiState();
  const [status, setStatus] = useState<HistoryStatus | null>(null);
  const [statusError, setStatusError] = useState(false);
  const [entries, setEntries] = useState<HistoryEntry[] | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [activeSearch, setActiveSearch] = useState("");
  const [listError, setListError] = useState<CommandError | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const actions = useAction();
  const listHeading = useRef<HTMLHeadingElement>(null);
  const ids = { list: useId(), search: useId(), count: useId(), copy: useId() };

  const refreshStatus = useCallback(() => {
    setStatusError(false);
    return bridge
      .invoke("get_history_status")
      .then((next) => {
        setStatus(next);
        return next;
      })
      .catch(() => {
        setStatusError(true);
        return null;
      });
  }, [bridge]);

  const loadFirstPage = useCallback(
    async (query: string) => {
      setListError(null);
      try {
        const page = await bridge.invoke("get_history", {
          query: { search: query || null, limit: HISTORY_PAGE_SIZE, cursor: null },
        });
        setEntries(page.entries);
        setNextCursor(page.nextCursor);
        return page;
      } catch (error) {
        // Never leave another query's entries under this one.
        setEntries(null);
        setNextCursor(null);
        setListError(toCommandError(error));
        return null;
      }
    },
    [bridge],
  );

  // Status first; entries only when there can be some.
  const reload = useCallback(
    async (query: string) => {
      const next = await refreshStatus();
      if (next && next.available && (next.enabled || next.entryCount > 0)) await loadFirstPage(query);
      else setEntries([]);
    },
    [refreshStatus, loadFirstPage],
  );

  useEffect(() => {
    void reload("");
  }, [reload]);

  // A finished take may have added an entry or consumed « sans historique »:
  // reload when the outcome changes, keeping the active search.
  const outcomeKey = ui.lastOutcome ? JSON.stringify([ui.lastOutcome, ui.draft?.take ?? null]) : "";
  const seenOutcome = useRef(outcomeKey);
  const searchRef = useRef(activeSearch);
  useEffect(() => {
    searchRef.current = activeSearch;
  }, [activeSearch]);
  useEffect(() => {
    if (outcomeKey === seenOutcome.current) return;
    seenOutcome.current = outcomeKey;
    void reload(searchRef.current);
  }, [outcomeKey, reload]);

  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") void reload(searchRef.current);
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [reload]);

  const runSearch = async (event: FormEvent) => {
    event.preventDefault();
    const query = search.trim();
    setActiveSearch(query);
    const page = await loadFirstPage(query);
    if (page) {
      announce(announcement(resultCountText(page.entries.length, page.nextCursor !== null, locale)));
    }
  };

  const clearSearch = async () => {
    setSearch("");
    setActiveSearch("");
    await loadFirstPage("");
    announce(announcement(m.history.searchClearedAnnouncement));
  };

  const loadMore = async () => {
    if (!nextCursor || loadingMore) return;
    setLoadingMore(true);
    setListError(null);
    try {
      const page = await bridge.invoke("get_history", {
        query: { search: activeSearch || null, limit: HISTORY_PAGE_SIZE, cursor: nextCursor },
      });
      setEntries((current) => [...(current ?? []), ...page.entries]);
      setNextCursor(page.nextCursor);
      announce(
        announcement(
          page.entries.length === 1
            ? m.history.loadedMoreOne
            : fmt(m.history.loadedMoreMany, { count: page.entries.length }),
        ),
      );
    } catch (error) {
      setListError(toCommandError(error));
    } finally {
      setLoadingMore(false);
    }
  };

  const setEnabled = async (enabled: boolean) => {
    const ok = await update("history", (s) => ({ ...s, history: { ...s.history, enabled } }));
    const next = await refreshStatus();
    if (ok) {
      announce(announcement(enabled ? m.history.enabledAnnouncement : m.history.disabledAnnouncement));
      if (enabled && next?.available) await loadFirstPage(activeSearch);
    }
  };

  const setRetention = async (retentionDays: number) => {
    const ok = await update("history", (s) => ({ ...s, history: { ...s.history, retentionDays } }));
    await refreshStatus();
    if (ok && status && (status.enabled || status.entryCount > 0)) await loadFirstPage(activeSearch);
  };

  const setSkipNext = async (skip: boolean) => {
    const result = await actions.run(() => bridge.invoke("skip_history_next_take", { skip }));
    if (result.ok) {
      setStatus(result.value);
      announce(announcement(skip ? m.history.skipNextOnAnnouncement : m.history.skipNextOffAnnouncement));
    }
  };

  const clearAll = async (disable: boolean) => {
    const result = await actions.run(() => bridge.invoke("clear_history", { disable }));
    if (!result.ok) return;
    setStatus(result.value);
    setEntries([]);
    setNextCursor(null);
    if (disable) {
      applyLocal((s) => ({ ...s, history: { ...s.history, enabled: false } }));
      // Its button disappears with the list: keep the keyboard on the page title.
      window.setTimeout(() => document.querySelector<HTMLElement>("[data-screen-title]")?.focus(), 0);
    } else {
      // The clear button becomes disabled and the entries are gone: keep focus on the list heading or page title.
      window.setTimeout(
        () => (listHeading.current ?? document.querySelector<HTMLElement>("[data-screen-title]"))?.focus(),
        0,
      );
    }
    announce(announcement(disable ? m.history.disabledAndClearedAnnouncement : m.history.clearedAnnouncement));
  };

  const removeEntry = async (id: string, index: number) => {
    const result = await actions.run(() => bridge.invoke("delete_history_entry", { id }));
    if (!result.ok) return;
    setStatus(result.value);
    setEntries((current) => (current ?? []).filter((entry) => entry.id !== id));
    announce(announcement(m.history.item.deletedAnnouncement));
    // Keep the keyboard position: next entry, else previous, else the list title.
    window.setTimeout(() => {
      const items = document.querySelectorAll<HTMLElement>("[data-history-entry-title]");
      const target = items[Math.min(index, items.length - 1)] ?? listHeading.current;
      target?.focus();
    }, 0);
  };

  if (!settings || (!status && !statusError)) {
    return (
      <div className="screen">
        <ScreenHeader title={m.history.title} />
        <p className="muted">{m.history.loading}</p>
      </div>
    );
  }

  const enabled = settings.history.enabled;
  const available = status?.available ?? true;
  const count = status?.entryCount ?? 0;
  const showList = available && (enabled || count > 0 || (entries?.length ?? 0) > 0);
  const historyError = errors.history;
  const days = entries ? groupByDay(entries, undefined, locale) : [];
  const positions = new Map(entries?.map((entry, index) => [entry.id, index]));

  return (
    <div className="screen history-screen">
      <ScreenHeader title={m.history.title}>
        {macos ? m.history.leadMacos : linux ? m.history.leadLinux : m.history.lead}
      </ScreenHeader>

      {statusError ? (
        <Notice
          tone="error"
          title={m.history.statusErrorTitle}
          testId="history-status-error"
          actions={
            <button type="button" className="btn btn--sm" onClick={() => void reload(activeSearch)}>
              {m.common.retry}
            </button>
          }
        />
      ) : null}

      {!available ? (
        <Notice tone="info" title={m.history.ephemeralTitle} testId="history-ephemeral">
          <p>{m.history.ephemeralP1}</p>
          <p>{m.history.ephemeralP2}</p>
        </Notice>
      ) : null}

      {/* The dictations first: on a wide sheet, Conservation sits beside them. */}
      {showList ? (
        <section className="history" aria-labelledby={ids.list}>
          <h2 id={ids.list} ref={listHeading} tabIndex={-1} className="section-title">
            {m.history.listHeading}
          </h2>
          <form role="search" className="history__search" onSubmit={(event) => void runSearch(event)}>
            <label htmlFor={ids.search} className="visually-hidden">
              {m.history.searchLabel}
            </label>
            <div className="history__search-row">
              <span className="history__search-field">
                <Glyph name="search" />
                <input
                  id={ids.search}
                  className="input"
                  type="search"
                  value={search}
                  placeholder={m.history.searchPlaceholder}
                  onChange={(event) => setSearch(event.currentTarget.value)}
                  autoComplete="off"
                  spellCheck={false}
                />
              </span>
              <button type="submit" className="btn">
                {m.history.searchButton}
              </button>
              {activeSearch ? (
                <button type="button" className="btn btn--ghost" onClick={() => void clearSearch()}>
                  {m.history.clearSearchButton}
                </button>
              ) : null}
            </div>
          </form>

          {entries === null ? (
            listError ? (
              <Notice
                tone="error"
                headingLevel={3}
                title={commandErrorText(listError, m.history.listReadErrorFallback, locale)}
                testId="history-list-error"
                actions={
                  <button type="button" className="btn btn--sm" onClick={() => void loadFirstPage(activeSearch)}>
                    {m.common.retry}
                  </button>
                }
              />
            ) : (
              <p className="muted">{m.common.loading}</p>
            )
          ) : entries.length === 0 ? (
            <div className="empty history__empty" data-testid="history-empty">
              <span className="empty__icon">
                <Glyph name={activeSearch ? "search" : "inbox"} />
              </span>
              {activeSearch ? (
                <>
                  <p className="empty__title">{m.history.emptySearchTitle}</p>
                  <p className="hint">{m.history.emptySearchHint}</p>
                </>
              ) : (
                <>
                  <p className="empty__title">{m.history.emptyTitle}</p>
                  <p className="hint">
                    {fmt(m.history.emptyHint, { days: daysLabel(settings.history.retentionDays, locale) })}
                  </p>
                </>
              )}
            </div>
          ) : (
            <>
              <p id={ids.copy} className="hint history__copy-note" data-testid="history-copy-note">
                {linux || macos ? m.history.copyNoteLinux : m.history.copyNote}
              </p>
              <ol className="history__days" aria-describedby={ids.count} data-testid="history-list">
                {days.map((day, index) => {
                  const dayId = `${ids.list}-day-${day.key}`;
                  const words = day.entries.reduce((sum, entry) => sum + wordCount(entry.text), 0);
                  // The last day may continue on the next page.
                  const partial = index === days.length - 1 && nextCursor !== null;
                  return (
                    <li key={day.key} className="history-day">
                      <p id={dayId} className="history-day__title">
                        <span className="history-day__name">{day.label}</span>{" "}
                        <span className="history-day__count">
                          {dayCountText(day.entries.length, words, partial, locale)}
                        </span>
                      </p>
                      <ul className="history__list" aria-labelledby={dayId}>
                        {day.entries.map((entry) => (
                          <HistoryItem
                            key={entry.id}
                            entry={entry}
                            copyNoteId={ids.copy}
                            onDelete={() => void removeEntry(entry.id, positions.get(entry.id) ?? 0)}
                          />
                        ))}
                      </ul>
                    </li>
                  );
                })}
              </ol>
            </>
          )}
          <p id={ids.count} className="visually-hidden">
            {entries
              ? entries.length === 1
                ? m.history.shownCountSrOne
                : fmt(m.history.shownCountSrMany, { count: entries.length })
              : ""}
          </p>

          {nextCursor ? (
            <div className="btn-row history__more">
              <button
                type="button"
                className="btn"
                aria-disabled={loadingMore || undefined}
                onClick={() => void loadMore()}
              >
                {loadingMore ? m.common.loading : m.history.loadMore}
              </button>
            </div>
          ) : null}
          {listError && entries !== null ? (
            <FieldError>{commandErrorText(listError, m.history.listReadErrorFallback, locale)}</FieldError>
          ) : null}
        </section>
      ) : null}

      <Card title={m.history.retentionCardTitle} className="history-keep">
        <Switch
          label={macos ? m.history.keepSwitchLabelMacos : m.history.keepSwitchLabel}
          description={macos ? m.history.keepSwitchDescMacos : linux ? m.history.keepSwitchDescLinux : m.history.keepSwitchDesc}
          checked={enabled}
          disabled={!available}
          onChange={(next) => void setEnabled(next)}
          error={historyError ? settingSaveErrorText(historyError, locale) : undefined}
        />
        <ChoiceGroup
          legend={m.history.retentionLegend}
          name="history-retention"
          variant="segmented"
          value={settings.history.retentionDays}
          options={HISTORY_DAY_CHOICES.map((d) => ({ value: d, label: daysLabel(d, locale) }))}
          onChange={(d) => void setRetention(d)}
          description={m.history.retentionDesc}
        />
        {enabled && available ? (
          <Switch
            label={m.history.skipNextLabel}
            description={m.history.skipNextDesc}
            checked={status?.skipNext ?? false}
            onChange={(next) => void setSkipNext(next)}
          />
        ) : null}
        <div className="stack stack--tight">
          <p className="hint" data-testid="history-count">
            {entryCountText(count, locale)}
            {!enabled && count > 0 ? m.history.keptUntilExpiryNote : null}
          </p>
          <div className="btn-row">
            <ConfirmButton
              small
              label={m.history.clearAllButton}
              question={
                count === 1
                  ? m.history.clearAllQuestionOne
                  : fmt(m.history.clearAllQuestionMany, { count })
              }
              confirmLabel={m.history.clearAllConfirm}
              disabled={count === 0 && (entries?.length ?? 0) === 0}
              onConfirm={() => clearAll(false)}
            />
            {enabled ? (
              <ConfirmButton
                small
                label={m.history.disableAndClearButton}
                question={m.history.disableAndClearQuestion}
                confirmLabel={m.history.disableAndClearButton}
                onConfirm={() => clearAll(true)}
              />
            ) : null}
          </div>
          {actions.error ? <FieldError>{commandErrorText(actions.error, undefined, locale)}</FieldError> : null}
        </div>
      </Card>

      {!showList && available && !enabled ? (
        <div className="empty history-off" data-testid="history-off">
          <span className="empty__icon">
            <Glyph name="history" />
          </span>
          <h2 className="section-title">{m.history.offTitle}</h2>
          <p className="hint">
            {fmt(macos ? m.history.offHintMacos : m.history.offHint, {
              days: daysLabel(settings.history.retentionDays, locale),
            })}
          </p>
        </div>
      ) : null}
    </div>
  );
}

interface HistoryItemProps {
  entry: HistoryEntry;
  /** The shared « Copier remplace… » note. */
  copyNoteId: string;
  onDelete: () => void;
}

function HistoryItem({ entry, copyNoteId, onDelete }: HistoryItemProps) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const linux = platform.os === "linux";
  const macos = platform.os === "macos";
  const m = useMessages(SCREENS);
  const bridge = useBridge();
  const announce = useAnnounce();
  const copy = useAction();
  const [copied, setCopied] = useState(false);
  const titleId = useId();
  const date = formatEntryDate(entry.createdAtMs, locale);
  const words = wordCount(entry.text);
  const lang = textLang(entry.language);

  const onCopy = async () => {
    setCopied(false);
    const result = await copy.run(() => bridge.invoke("copy_history_entry", { id: entry.id }));
    if (result.ok) {
      setCopied(true);
      announce(announcement(m.history.item.copiedAnnouncement));
    } else {
      announce(announcement(clipboardErrorText(result.error, locale, platform.os)));
    }
  };

  return (
    <li className="history-item" data-testid="history-entry">
      <article aria-labelledby={titleId}>
        {/* The day is the group's label: the time is shown, the full date is read. */}
        <h3 id={titleId} className="history-item__date" tabIndex={-1} data-history-entry-title>
          <time dateTime={new Date(entry.createdAtMs).toISOString()}>
            <span className="history-item__time" aria-hidden="true">
              {formatEntryTime(entry.createdAtMs, locale)}
            </span>
            <span className="visually-hidden">{date}</span>
          </time>
        </h3>
        {entry.text !== null ? (
          <p className="history-item__text" lang={lang} dir="auto" data-testid="history-text">
            {entry.text}
          </p>
        ) : (
          <p className="history-item__unreadable">
            {macos ? m.history.item.unreadableMacos : linux ? m.history.item.unreadableLinux : m.history.item.unreadable}
          </p>
        )}
        <p className="history-item__meta">
          {entryMeta(entry.language, entry.profile, formatExpiry(entry.expiresAtMs, undefined, locale), locale)}
        </p>
        {words > 0 ? <p className="history-item__words">{wordsText(words, locale)}</p> : null}
        <div className="history-item__actions">
          <button
            type="button"
            className="btn btn--sm history-item__copy"
            title={m.history.item.copy}
            disabled={entry.text === null}
            aria-describedby={copyNoteId}
            onClick={() => void onCopy()}
          >
            <Glyph name={copied ? "check" : "copy"} />
            <span className="btn__label">{m.history.item.copy}</span>
            <span className="visually-hidden">{fmt(m.history.item.ofDateSr, { date })}</span>
          </button>
          <button
            type="button"
            className="btn btn--sm btn--ghost history-item__delete"
            title={m.history.item.delete}
            onClick={onDelete}
          >
            <Glyph name="trash" />
            <span className="btn__label">{m.history.item.delete}</span>
            <span className="visually-hidden">{fmt(m.history.item.ofDateSr, { date })}</span>
          </button>
        </div>
        {copied ? (
          <p className="history-item__feedback">
            <Glyph name="check" />
            {m.history.item.copiedFeedback}
          </p>
        ) : null}
        {copy.error ? <FieldError>{clipboardErrorText(copy.error, locale, platform.os)}</FieldError> : null}
      </article>
    </li>
  );
}
