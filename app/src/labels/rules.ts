// Localized explanations of personal-rule conflicts (text/personal.rs
// `validate_rules`). Shown next to the rules involved; never announced.

import type { Locale } from "../i18n/locale";
import type { RuleConflict, RuleKind, RuleRef } from "../ipc/contract";

/** Quoted name of a rule as the person wrote it, for visible text only. */
export type DescribeRule = (ref: RuleRef) => string;

const MATCH_FIELD: Record<Locale, Record<RuleKind, string>> = {
  fr: {
    lexicon: "« Rambler écrit »",
    expression: "Le déclencheur",
  },
  en: {
    lexicon: "“Rambler writes”",
    expression: "The trigger",
  },
};

/**
 * Message for one side of a conflict. `side` is "rule" for `conflict.rule`
 * and "related" for `conflict.related`.
 */
export function conflictText(
  conflict: RuleConflict,
  side: "rule" | "related",
  describe: DescribeRule,
  locale: Locale = "fr",
): string {
  const own = side === "rule" ? conflict.rule : (conflict.related ?? conflict.rule);
  const other = side === "rule" ? conflict.related : conflict.rule;
  const otherName = other ? describe(other) : locale === "en" ? "another rule" : "une autre règle";
  const field = MATCH_FIELD[locale][own.kind];
  if (locale === "en") {
    switch (conflict.reason) {
      case "emptyMatch":
        return own.kind === "lexicon" ? "“Rambler writes” is empty." : "The trigger is empty.";
      case "emptyReplacement":
        return own.kind === "lexicon" ? "“I want” is empty." : "The text to insert is empty.";
      case "noMatchableWords":
        return `${field} contains no words: only punctuation or symbols.`;
      case "multilineMatch":
        return `${field} must fit on a single line.`;
      case "duplicateHeard":
        return `Same word as rule ${otherName}: keep only one enabled.`;
      case "duplicateTrigger":
        return `Same trigger as shortcut ${otherName}: keep only one enabled.`;
      case "triggerShadowsHeard":
        return side === "rule"
          ? `This trigger appears inside dictionary word ${otherName}: the shortcut would run first.`
          : `Contains trigger ${otherName}: the shortcut would run before this word.`;
      case "triggerOverlap":
        return side === "rule"
          ? `This trigger is contained inside trigger ${otherName}.`
          : `Contains the shorter trigger ${otherName}.`;
      case "tooManyRules":
        return own.kind === "lexicon"
          ? "Too many words in the dictionary: remove some before adding more."
          : "Too many saved shortcuts: remove some before adding more.";
      case "fieldTooLong":
        return "A field in this rule exceeds the maximum allowed length.";
    }
  }
  switch (conflict.reason) {
    case "emptyMatch":
      return own.kind === "lexicon" ? "« Rambler écrit » est vide." : "Le déclencheur est vide.";
    case "emptyReplacement":
      return own.kind === "lexicon" ? "« Je veux » est vide." : "Le texte à insérer est vide.";
    case "noMatchableWords":
      return `${field} ne contient aucun mot : seulement de la ponctuation ou des symboles.`;
    case "multilineMatch":
      return `${field} doit tenir sur une seule ligne.`;
    case "duplicateHeard":
      return `Même mot que la règle ${otherName} : gardez-en une seule active.`;
    case "duplicateTrigger":
      return `Même déclencheur que l’expression ${otherName} : gardez-en une seule active.`;
    case "triggerShadowsHeard":
      return side === "rule"
        ? `Ce déclencheur se trouve dans le mot ${otherName} du lexique : l’expression passerait avant ce mot.`
        : `Contient le déclencheur ${otherName} : l’expression passerait avant ce mot.`;
    case "triggerOverlap":
      return side === "rule"
        ? `Ce déclencheur est contenu dans le déclencheur ${otherName}.`
        : `Contient le déclencheur plus court ${otherName}.`;
    case "tooManyRules":
      return own.kind === "lexicon"
        ? "Trop de mots dans le dictionnaire : supprimez-en avant d’en ajouter."
        : "Trop d’expressions enregistrées : supprimez-en avant d’en ajouter.";
    case "fieldTooLong":
      return "Un champ de cette règle dépasse la longueur maximale autorisée.";
  }
}

/** Conflict messages concerning one rule (as `rule` or as `related`). */
export function conflictsFor(
  ref: RuleRef,
  conflicts: RuleConflict[],
  describe: DescribeRule,
  locale: Locale = "fr",
): string[] {
  const messages: string[] = [];
  for (const conflict of conflicts) {
    if (conflict.rule.kind === ref.kind && conflict.rule.id === ref.id) {
      messages.push(conflictText(conflict, "rule", describe, locale));
    } else if (conflict.related && conflict.related.kind === ref.kind && conflict.related.id === ref.id) {
      messages.push(conflictText(conflict, "related", describe, locale));
    }
  }
  return messages;
}

export function conflictSummary(count: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    return count === 1
      ? "1 conflict prevents saving. Fix or disable the highlighted rule."
      : `${count} conflicts prevent saving. Fix or disable the highlighted rules.`;
  }
  return count === 1
    ? "1 conflit empêche l’enregistrement. Corrigez ou désactivez la règle signalée."
    : `${count} conflits empêchent l’enregistrement. Corrigez ou désactivez les règles signalées.`;
}
