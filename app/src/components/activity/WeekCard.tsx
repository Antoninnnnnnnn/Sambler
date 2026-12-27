// Mots par jour: the last seven days as columns from a zero baseline, round
// ticks, the busiest day and today labelled, every value in the table view.

import { useMemo } from "react";
import { fmt, useLocale, useMessages, type Locale } from "../../i18n";
import { FEATURES } from "../../i18n/features";
import type { ActivityStats } from "../../ipc/contract";
import { formatCount, takesText } from "../../labels/fr";
import { formatFigure, relativeDay, shortDay, shortWeekday, wordsText } from "./format";
import { barAxis, lastDays, type DayBar } from "./model";
import { ActivityCard, DataTable, useChartTip } from "./parts";

function spoken(bar: DayBar, today: Date, locale: Locale): string {
  const value =
    bar.words === null ? FEATURES[locale].activity.week.dataUnavailable : wordsText(bar.words, locale);
  return `${relativeDay(bar.date, today, locale)}, ${value}`;
}

export function WeekCard({ activity }: { activity: ActivityStats }) {
  const locale = useLocale();
  const t = useMessages(FEATURES).activity.week;
  const bars = useMemo(() => lastDays(activity, 7), [activity]);
  const { hostRef, handlers, tooltip } = useChartTip();
  if (bars.length === 0) return null;

  const today = bars[bars.length - 1].date;
  const values = bars.map((bar) => bar.words ?? 0);
  const total = values.reduce((sum, value) => sum + value, 0);
  const max = Math.max(...values);
  const axis = barAxis(max);
  const busiest = max > 0 ? values.lastIndexOf(max) : -1;
  const unknown = bars.filter((bar) => bar.words === null).length;
  const sep = locale === "en" ? "; " : " ; ";
  const label =
    fmt(t.ariaPrefix, { items: bars.map((bar) => spoken(bar, today, locale)).join(sep) }) +
    (unknown ? "" : fmt(t.ariaTotal, { total: wordsText(total, locale) }));

  return (
    <ActivityCard
      title={t.title}
      meta={`${t.metaPrefix}${unknown ? t.partialTotal : ""}${wordsText(total, locale)}`}
      className="activity-week"
      testId="activity-week"
    >
      <figure className="week-chart">
        <div className="week-chart__frame" ref={hostRef} {...handlers}>
          <div className="week-chart__plot" role="img" aria-label={label} data-testid="week-chart">
            {axis.ticks.map((tick) => (
              <span key={tick} className="week-chart__tick" style={{ bottom: `${(tick / axis.max) * 100}%` }}>
                <span className="week-chart__tick-label">{formatFigure(tick, locale)}</span>
              </span>
            ))}
            <div className="week-chart__bars">
              {bars.map((bar, index) => {
                const words = bar.words;
                const labelled = words === null || words === 0 || index === busiest || bar.today;
                return (
                  <div
                    key={bar.key}
                    className="week-chart__col"
                    data-today={bar.today || undefined}
                    data-tip-anchor="first"
                    data-tip-value={words === null ? t.dataUnavailable : wordsText(words, locale)}
                    data-tip-label={
                      bar.today
                        ? fmt(t.todayLabel, { day: shortDay(bar.date, locale) })
                        : shortDay(bar.date, locale)
                    }
                  >
                    {labelled ? (
                      <span className="week-chart__value" data-unknown={words === null || undefined}>
                        {words === null ? "—" : formatFigure(words, locale)}
                      </span>
                    ) : null}
                    <span
                      className="week-chart__bar"
                      data-today={bar.today || undefined}
                      style={{ height: `${((words ?? 0) / axis.max) * 100}%` }}
                    />
                  </div>
                );
              })}
            </div>
          </div>
          <div className="week-chart__days" aria-hidden="true">
            {bars.map((bar) => (
              <span key={bar.key} data-today={bar.today || undefined}>
                {bar.today ? t.todayShort : shortWeekday(bar.date, locale)}
              </span>
            ))}
          </div>
          {tooltip}
        </div>
        <DataTable
          summary={t.tableSummary}
          caption={t.tableCaption}
          columns={[{ text: t.colDay }, { text: t.colWords, numeric: true }, { text: t.colTakes, numeric: true }]}
          rows={bars.map((bar) => ({
            key: bar.key,
            cells: [
              { text: relativeDay(bar.date, today, locale), strong: bar.today },
              bar.words === null
                ? { text: t.unavailable, numeric: true }
                : { text: formatCount(bar.words, locale), numeric: true },
              bar.takes === null
                ? { text: t.unavailable, numeric: true }
                : { text: formatCount(bar.takes, locale), spoken: takesText(bar.takes, locale), numeric: true },
            ],
          }))}
          testId="week-table"
        />
      </figure>
    </ActivityCard>
  );
}
