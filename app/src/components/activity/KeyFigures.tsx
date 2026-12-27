// The four key figures: words, takes, words per minute and time saved
// against typing at 40 words per minute. An unknown value says so; it is
// never shown as 0.

import { useId, type ReactNode } from "react";
import { useLocale, useMessages, type Locale } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import { formatFigure, spokenDuration, splitMinutes } from "./format";
import type { KeyFigures as Figures } from "./model";

interface Tile {
  key: string;
  label: string;
  /** Second line of the label (method, or why the value is unknown). */
  detail?: string;
  value: ReactNode;
}

function Duration({ minutes, locale }: { minutes: number; locale: Locale }) {
  const { hours, minutes: rest } = splitMinutes(minutes);
  return (
    <>
      <span aria-hidden="true">
        {hours > 0 ? (
          locale === "en" ? (
            <>
              {formatFigure(hours, locale)}
              <small>h</small> {String(rest).padStart(2, "0")}
              <small>m</small>
            </>
          ) : (
            <>
              {formatFigure(hours, locale)}
              <small>h</small>
              {String(rest).padStart(2, "0")}
            </>
          )
        ) : (
          <>
            {rest}
            <small>min</small>
          </>
        )}
      </span>
      <span className="visually-hidden">{spokenDuration(minutes, locale)}</span>
    </>
  );
}

export function KeyFigures({ figures }: { figures: Figures }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).activity.figures;
  const headingId = useId();
  const { words, takes, wpm, saved } = figures;
  const isSingular = (n: number | null) => n !== null && (locale === "en" ? n === 1 : n < 2);
  const unknown = (
    <>
      <span aria-hidden="true">—</span>
      <span className="visually-hidden">{t.unavailable}</span>
    </>
  );
  const tiles: Tile[] = [
    {
      key: "words",
      label: isSingular(words) ? t.wordSingular : t.wordPlural,
      detail: words === null ? t.totalUnavailable : undefined,
      value: words === null ? unknown : formatFigure(words, locale),
    },
    {
      key: "takes",
      label: isSingular(takes) ? t.takeSingular : t.takePlural,
      detail: takes === null ? t.totalUnavailable : undefined,
      value: takes === null ? unknown : formatFigure(takes, locale),
    },
    {
      key: "wpm",
      label: t.wpmLabel,
      detail: wpm === null ? t.wpmUnavailable : undefined,
      value: wpm === null ? unknown : formatFigure(wpm, locale),
    },
    {
      key: "saved",
      label: saved && isSingular(saved.minutes) ? t.savedSingular : t.savedPlural,
      detail: saved === null ? t.savedUnknown : saved.estimated ? t.savedEstimated : t.savedMeasured,
      value: saved === null ? unknown : <Duration minutes={saved.minutes} locale={locale} />,
    },
  ];

  return (
    <section className="activity-figures" aria-labelledby={headingId} data-testid="activity-figures">
      <h2 id={headingId} className="visually-hidden">
        {t.heading}
      </h2>
      <dl className="activity-figures__grid">
        {tiles.map((tile) => (
          <div key={tile.key} className="activity-figure" data-testid={`figure-${tile.key}`}>
            <dt className="activity-figure__label">
              {tile.label}
              {tile.detail ? (
                <>
                  <span className="visually-hidden">, </span>
                  <span className="activity-figure__detail">{tile.detail}</span>
                </>
              ) : null}
            </dt>
            <dd className="activity-figure__value">{tile.value}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}
