// Dictated text of one result, as plain React text (never HTML), with every
// gap marked in place: « [passage manquant] », « [à revoir] »…

import { useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import type { DraftPart, DraftView } from "../ipc/contract";
import { gapHelp, gapLabel, type GapKind } from "../labels/recents";

export function DraftParts({ parts }: { parts: DraftPart[] }) {
  const locale = useLocale();
  return (
    <>
      {parts.map((part, index) => {
        const separator = index > 0 ? " " : "";
        if (part.status === "admitted") {
          return (
            <span key={index}>
              {separator}
              <bdi>{part.text ?? ""}</bdi>
            </span>
          );
        }
        return (
          <span key={index}>
            {separator}
            <span className={`gap gap--${part.status}`} data-gap={part.status}>
              <span className="visually-hidden">[</span>
              {gapLabel(part.status, locale)}
              <span className="visually-hidden">]</span>
            </span>
            {part.status === "needs-review" && part.text ? (
              <>
                {" "}
                <mark className="review-text">
                  <bdi>{part.text}</bdi>
                </mark>
              </>
            ) : null}
          </span>
        );
      })}
    </>
  );
}

/** The full text when the take is complete, else its parts with the gaps marked. */
export function DraftText({ view }: { view: DraftView }) {
  return view.fullText !== null ? <>{view.fullText}</> : <DraftParts parts={view.parts} />;
}

export function gapKinds(parts: DraftPart[]): GapKind[] {
  const kinds = new Set<GapKind>();
  for (const part of parts) if (part.status !== "admitted") kinds.add(part.status);
  return [...kinds];
}

export function GapLegend({ kinds, idPrefix }: { kinds: GapKind[]; idPrefix: string }) {
  const locale = useLocale();
  const m = useMessages(COMMON).recents;
  if (kinds.length === 0) return null;
  return (
    <ul className="gap-legend" aria-label={m.gapLegendAria}>
      {kinds.map((kind) => (
        <li key={kind} id={`${idPrefix}-gap-${kind}`} data-testid={`gap-help-${kind}`}>
          <span className={`gap gap--${kind}`}>{gapLabel(kind, locale)}</span>
          {m.gapLegendColon}
          {gapHelp(kind, locale)}
        </li>
      ))}
    </ul>
  );
}
