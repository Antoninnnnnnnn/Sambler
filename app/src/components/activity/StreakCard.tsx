// Série: days in a row, the record, and the map of the last 16 weeks (one
// cell per day, Monday at the top, a linear scale of words per day). Today
// is ringed; the streak in progress and the record are marked under the map.

import { useMemo, type CSSProperties } from "react";
import { fmt, useLocale, useMessages, type Locale } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import type { ActivityStats } from "../../ipc/contract";
import { formatCount } from "../../labels/fr";
import { Glyph } from "../Icon";
import { daysText, formatDay, formatFigure, rangeText, shortDay, shortMonth, wordsText } from "./format";
import { buildDayMap, HEAT_LEVELS, type DayMap, type MapCell, type Streak } from "./model";
import { ActivityCard, DataTable, useChartTip, type TableCell } from "./parts";

const WEEKDAYS_BY_LOCALE = {
  fr: [
    ["lun.", "lundi"],
    ["mar.", "mardi"],
    ["mer.", "mercredi"],
    ["jeu.", "jeudi"],
    ["ven.", "vendredi"],
    ["sam.", "samedi"],
    ["dim.", "dimanche"],
  ],
  en: [
    ["Mon", "Monday"],
    ["Tue", "Tuesday"],
    ["Wed", "Wednesday"],
    ["Thu", "Thursday"],
    ["Fri", "Friday"],
    ["Sat", "Saturday"],
    ["Sun", "Sunday"],
  ],
} as const;

const within = (cell: MapCell, streak: Streak | null) =>
  Boolean(streak && cell.date >= streak.from && cell.date <= streak.to);

function cellTip(cell: MapCell, map: DayMap, locale: Locale): { value: string; label: string } | null {
  if (cell.kind === "outside" || cell.kind === "future") return null;
  const t = FEATURES[locale].activity.streak;
  const value =
    cell.kind === "missing" ? t.dataUnavailable : cell.words ? wordsText(cell.words, locale) : t.noDictation;
  const notes = [shortDay(cell.date, locale)];
  if (cell.today) notes.push(t.today);
  if (within(cell, map.current)) notes.push(map.recordIsCurrent ? t.recordStreakCurrent : t.currentStreak);
  else if (within(cell, map.record)) notes.push(t.record);
  return { value, label: notes.join(" · ") };
}

function mapSummary(map: DayMap, weeks: number, locale: Locale): string {
  const active = map.cells.filter((cell) => cell.kind === "day" && (cell.words ?? 0) > 0).length;
  const missing = map.cells.filter((cell) => cell.kind === "missing").length;
  if (locale === "en") {
    const parts = [
      `Dictation heatmap over ${weeks} weeks, ${rangeText(map.first, map.last, map.last, locale)}: ` +
        `${active} ${active === 1 ? "day" : "days"} with at least one dictation`,
    ];
    if (missing) parts.push(`${missing} ${missing === 1 ? "day" : "days"} without data`);
    if (map.current) {
      parts.push(`current streak of ${daysText(map.current.length, locale)} since ${formatDay(map.current.from, map.last, locale)}`);
    }
    if (map.record && !map.recordIsCurrent) {
      parts.push(`best streak of ${daysText(map.record.length, locale)} ${rangeText(map.record.from, map.record.to, map.last, locale)}`);
    }
    return `${parts.join("; ")}. The day-by-day breakdown is in the table below.`;
  }
  const parts = [
    `Carte des jours dictés sur ${weeks} semaines, ${rangeText(map.first, map.last, map.last, locale)} : ` +
      `${active} ${active < 2 ? "jour" : "jours"} avec au moins une dictée`,
  ];
  if (missing) parts.push(`${missing} ${missing < 2 ? "jour" : "jours"} sans donnée`);
  if (map.current) parts.push(`série en cours de ${daysText(map.current.length, locale)} depuis le ${formatDay(map.current.from, map.last, locale)}`);
  if (map.record && !map.recordIsCurrent) {
    parts.push(`record de ${daysText(map.record.length, locale)} ${rangeText(map.record.from, map.record.to, map.last, locale)}`);
  }
  return `${parts.join(" ; ")}. Le détail jour par jour est dans le tableau qui suit.`;
}

function Mark({ streak, kind, label, weeks }: { streak: Streak; kind: "current" | "record"; label: string; weeks: number }) {
  if (!streak.weeks) return null;
  const { from, to } = streak.weeks;
  const style: CSSProperties = { gridColumn: `${from + 1} / ${to + 2}`, gridRow: kind === "current" ? 1 : 2 };
  const end = (from + to + 1) / 2 > weeks / 2;
  return (
    <span className={`daymap__mark daymap__mark--${kind}${end ? " daymap__mark--end" : ""}`} style={style}>
      <span className="daymap__mark-line" />
      <span className="daymap__mark-label">{label}</span>
    </span>
  );
}

function DayMapChart({ map, weeks }: { map: DayMap; weeks: number }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).activity.streak;
  const weekdays = WEEKDAYS_BY_LOCALE[locale];
  const { hostRef, handlers, tooltip } = useChartTip();
  const style = { "--weeks": map.weeks } as CSSProperties;

  const columns: TableCell[] = [
    { text: t.colWeek },
    ...weekdays.map(([text, spoken]) => ({ text, spoken, numeric: true })),
    { text: t.colTotal, numeric: true },
  ];
  const rows = Array.from({ length: map.weeks }, (_, week) => {
    const cells = map.cells.slice(week * 7, week * 7 + 7);
    const total = cells.reduce((sum, cell) => sum + (cell.words ?? 0), 0);
    const hasData = cells.some((cell) => cell.kind === "day");
    return {
      key: cells[0].key,
      cells: [
        { text: fmt(t.weekOf, { day: formatDay(cells[0].date, map.last, locale) }) },
        ...cells.map((cell): TableCell => {
          if (cell.kind === "outside") return { text: "—", spoken: t.outsidePeriod, numeric: true };
          if (cell.kind === "future") return { text: "—", spoken: t.upcoming, numeric: true };
          if (cell.kind === "missing") return { text: t.unavailable, numeric: true };
          const value = formatCount(cell.words ?? 0, locale);
          return cell.today
            ? { text: value, spoken: fmt(t.todaySpoken, { value }), numeric: true, strong: true }
            : { text: value, numeric: true };
        }),
        hasData ? { text: formatCount(total, locale), numeric: true, strong: true } : { text: t.unavailable, numeric: true },
      ],
    };
  });

  const currentLabel = map.recordIsCurrent ? t.recordStreakCurrent : t.currentStreak;

  return (
    <figure className="daymap" style={style}>
      <div className="daymap__frame" ref={hostRef} {...handlers}>
        <div className="daymap__months" aria-hidden="true">
          {map.months.map((month) => (
            <span key={month.week} style={{ gridColumn: month.week + 1 }}>
              {shortMonth(month.date, locale)}
            </span>
          ))}
        </div>
        <div className="daymap__weekdays" aria-hidden="true">
          {weekdays.map(([short], index) => (
            <span key={short}>{index % 2 === 0 ? short.replace(".", "") : ""}</span>
          ))}
        </div>
        <div className="daymap__cells" role="img" aria-label={mapSummary(map, weeks, locale)} data-testid="daymap">
          {map.cells.map((cell) => {
            const tip = cellTip(cell, map, locale);
            return (
              <span
                key={cell.key}
                className="daymap__cell"
                data-kind={cell.kind}
                data-level={cell.kind === "day" ? cell.level : undefined}
                data-today={cell.today || undefined}
                data-tip-value={tip?.value}
                data-tip-label={tip?.label}
              />
            );
          })}
        </div>
        {map.current?.weeks || (map.record?.weeks && !map.recordIsCurrent) ? (
          <div className="daymap__marks" aria-hidden="true">
            {map.current ? (
              <Mark streak={map.current} kind="current" weeks={map.weeks} label={`${currentLabel} · ${daysText(map.current.length, locale)}`} />
            ) : null}
            {map.record && !map.recordIsCurrent ? (
              <Mark streak={map.record} kind="record" weeks={map.weeks} label={`${t.record} · ${daysText(map.record.length, locale)}`} />
            ) : null}
          </div>
        ) : null}
        {tooltip}
      </div>
      <figcaption className="daymap__legend">
        <span className="daymap__legend-title">{t.legendTitle}</span>
        <ul className="daymap__legend-scale">
          <li>
            <span className="daymap__swatch" data-level={0} />0
          </li>
          {map.scale.bounds.slice(0, HEAT_LEVELS).map((bound, index) => (
            <li key={bound}>
              <span className="daymap__swatch" data-level={index + 1} />
              <span aria-hidden="true">≤ {formatFigure(bound, locale)}</span>
              <span className="visually-hidden">
                {index === 0
                  ? fmt(t.legendRangeFirst, { to: formatFigure(bound, locale) })
                  : fmt(t.legendRange, {
                      from: formatFigure(map.scale.bounds[index - 1] + 1, locale),
                      to: formatFigure(bound, locale),
                    })}
              </span>
            </li>
          ))}
          <li>
            <span className="daymap__swatch daymap__swatch--today" />
            {t.today}
          </li>
        </ul>
      </figcaption>
      <DataTable
        summary={t.tableSummary}
        caption={fmt(t.tableCaption, { weeks })}
        columns={columns}
        rows={rows}
        testId="daymap-table"
      />
    </figure>
  );
}

export function StreakCard({ activity }: { activity: ActivityStats }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).activity.streak;
  const map = useMemo(() => buildDayMap(activity), [activity]);
  const weeks = Math.max(1, Math.round(activity.days.length / 7));
  const streak = activity.currentStreak;
  const today = map?.last ?? new Date();
  const lastWords = activity.days[activity.days.length - 1]?.words ?? 0;

  let hint: string | null = null;
  if (streak === 0) hint = t.hintNone;
  else if (lastWords === 0) hint = t.hintExtend;

  const record = map?.record;
  const singular = locale === "en" ? streak === 1 : streak < 2;
  return (
    <ActivityCard title={t.title} meta={fmt(t.metaWeeks, { weeks })} className="activity-streak" testId="activity-streak">
      <div className="streak">
        <p className="streak__now" data-testid="streak-current">
          <span className="streak__number">{formatFigure(streak, locale)}</span>
          <span className="streak__unit"> {singular ? t.dayInARowSingular : t.dayInARowPlural}</span>
        </p>
        {record ? (
          <p className="streak__record" data-testid="streak-record">
            <Glyph name="activity" />
            <span>
              {t.recordPrefix}
              <strong>{daysText(record.length, locale)}</strong>
              {map.recordIsCurrent ? t.recordIsCurrentSuffix : `, ${rangeText(record.from, record.to, today, locale)}`}
            </span>
          </p>
        ) : null}
      </div>
      {hint ? <p className="streak__hint">{hint}</p> : null}
      {map ? <DayMapChart map={map} weeks={weeks} /> : null}
    </ActivityCard>
  );
}
