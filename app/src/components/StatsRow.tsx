// Usage counters from `get_stats`: words today, this week, in total, and the
// average speed, and a quiet way to Activité. Counts only, never text. Hidden
// if the counters cannot be read.

import { useId } from "react";
import { fmt, useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { formatCount, takesText, wordsUnit } from "../labels/fr";
import { useNavigation } from "../state/navigation";
import { useStats } from "../state/stats";
import { Glyph } from "./Icon";
import "./StatsRow.css";

export function StatsRow() {
  const locale = useLocale();
  const m = useMessages(COMMON).stats;
  const { stats } = useStats();
  const { go } = useNavigation();
  const headingId = useId();
  if (!stats) return null;

  const tiles = [
    { key: "today", value: formatCount(stats.wordsToday, locale), unit: wordsUnit(stats.wordsToday, locale), label: m.today },
    {
      key: "week",
      value: formatCount(stats.wordsThisWeek, locale),
      unit: wordsUnit(stats.wordsThisWeek, locale),
      label: m.week,
    },
    {
      key: "total",
      value: formatCount(stats.wordsTotal, locale),
      unit: wordsUnit(stats.wordsTotal, locale),
      label: fmt(m.total, { takes: takesText(stats.takesTotal, locale) }),
    },
    stats.averageWpm !== null
      ? { key: "wpm", value: formatCount(stats.averageWpm, locale), unit: m.wpmUnit, label: m.averageSpeed }
      : { key: "wpm", value: "—", unit: "", label: m.averageSpeedEmpty },
  ];

  return (
    <section className="stats" aria-labelledby={headingId} data-testid="stats">
      <h2 id={headingId} className="visually-hidden">
        {m.headingSr}
      </h2>
      <dl className="stats__grid">
        {tiles.map((tile) => (
          <div key={tile.key} className="stats__tile" data-testid={`stat-${tile.key}`}>
            <dt className="stats__label">{tile.label}</dt>
            <dd className="stats__value">
              <span className="stats__number">{tile.value}</span>
              {tile.unit ? <span className="stats__unit"> {tile.unit}</span> : null}
            </dd>
          </div>
        ))}
      </dl>
      <p className="stats__more">
        <button type="button" className="link-btn" onClick={() => go("activity")}>
          {m.viewActivity}
          <Glyph name="arrow-right" />
        </button>
      </p>
    </section>
  );
}
