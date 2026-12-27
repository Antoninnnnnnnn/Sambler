// Localized copy of the Style screen: profiles, light rules, dictation
// commands and per-application styles. Inputs are settings and application
// names only, never dictated text.

import type { Locale } from "../i18n/locale";
import type { AppStyle, Language, PlatformOs, RenderProfile, TextOptions } from "../ipc/contract";
import { languageLabel } from "./languages";

/**
 * French typography: a no-break space before « : ; ! ? » and inside « ».
 * Lets the French copy below be written with ordinary spaces.
 */
export function nb(text: string): string {
  return text.replace(/ ([:;!?»])/g, " $1").replace(/« /g, "« ");
}

export const PROFILE_LABELS: Record<RenderProfile, string> = {
  natural: "Naturel",
  faithful: "Fidèle",
};

export const PROFILE_LABELS_EN: Record<RenderProfile, string> = {
  natural: "Natural",
  faithful: "Faithful",
};

export function profileLabels(locale: Locale = "fr"): Record<RenderProfile, string> {
  return locale === "en" ? PROFILE_LABELS_EN : PROFILE_LABELS;
}

export const PROFILE_DESCRIPTIONS: Record<RenderProfile, string> = {
  natural: "Ponctuation, espaces et majuscules légèrement corrigés, sans changer vos mots.",
  faithful: "La transcription de Rambler telle quelle, ponctuation comprise.",
};

export const PROFILE_DESCRIPTIONS_EN: Record<RenderProfile, string> = {
  natural: "Lightly cleans up punctuation, spacing, and capitalization without changing your words.",
  faithful: "Rambler’s transcription as-is, punctuation included.",
};

export function profileDescriptions(locale: Locale = "fr"): Record<RenderProfile, string> {
  return locale === "en" ? PROFILE_DESCRIPTIONS_EN : PROFILE_DESCRIPTIONS;
}

/** Every text option, in display order (the last one arrived with milestone 5). */
export type TextOptionKey = keyof TextOptions;
export const TEXT_OPTION_KEYS: TextOptionKey[] = ["lightPunctuation", "typographicSpaces", "sentenceCase", "voiceCommands"];

export const TEXT_OPTION_LABELS: Record<TextOptionKey, string> = {
  lightPunctuation: "Ponctuation légère",
  typographicSpaces: "Espaces typographiques",
  sentenceCase: "Majuscule de phrase",
  voiceCommands: "Commandes de dictée",
};

export const TEXT_OPTION_LABELS_EN: Record<TextOptionKey, string> = {
  lightPunctuation: "Light punctuation",
  typographicSpaces: "Typographic spacing",
  sentenceCase: "Sentence capitalization",
  voiceCommands: "Voice commands",
};

export function textOptionLabels(locale: Locale = "fr"): Record<TextOptionKey, string> {
  return locale === "en" ? TEXT_OPTION_LABELS_EN : TEXT_OPTION_LABELS;
}

export const TEXT_OPTION_DESCRIPTIONS: Record<TextOptionKey, string> = {
  lightPunctuation: "Corrige les petits accrocs de ponctuation (virgules doublées, espace manquant après une ponctuation, espace en trop avant un point).",
  typographicSpaces: nb("Espaces fines avant « ; ! ? » et « : », et guillemets français « » à la place des guillemets droits."),
  sentenceCase: "Met une majuscule au début de chaque phrase.",
  voiceCommands: nb("« À la ligne », « ouvrez les guillemets »… deviennent de la mise en page."),
};

export const TEXT_OPTION_DESCRIPTIONS_EN: Record<TextOptionKey, string> = {
  lightPunctuation: "Fixes minor punctuation glitches (double commas, missing space after punctuation, stray space before periods).",
  typographicSpaces: "Cleans up spacing around punctuation (and applies French guillemets when dictating in French).",
  sentenceCase: "Capitalizes the first letter of each sentence.",
  voiceCommands: "“New line”, “open quote”… turn into layout formatting.",
};

export function textOptionDescriptions(locale: Locale = "fr"): Record<TextOptionKey, string> {
  return locale === "en" ? TEXT_OPTION_DESCRIPTIONS_EN : TEXT_OPTION_DESCRIPTIONS;
}

/** Lower-case form after « avec » / « sans » or "with" / "without". */
const OPTION_PHRASES: Record<Locale, Record<TextOptionKey, string>> = {
  fr: {
    lightPunctuation: "ponctuation légère",
    typographicSpaces: "espaces typographiques",
    sentenceCase: "majuscule de phrase",
    voiceCommands: "commandes de dictée",
  },
  en: {
    lightPunctuation: "light punctuation",
    typographicSpaces: "typographic spacing",
    sentenceCase: "sentence capitalization",
    voiceCommands: "voice commands",
  },
};

// ------------------------------------------------------------------ dictation commands

export const VOICE_COMMANDS_SAMPLE =
  "bonjour Claire, à la ligne le client a dit ouvrez les guillemets c'est parfait fermez les guillemets, nouveau paragraphe à bientôt";

export const VOICE_COMMANDS_SAMPLE_EN =
  "hello Claire, new line the client said open quote it looks great close quote, new paragraph talk soon";

export function voiceCommandsSample(language: Language, locale: Locale = "fr"): string {
  if (language === "english" || (language !== "french" && locale === "en")) {
    return VOICE_COMMANDS_SAMPLE_EN;
  }
  return VOICE_COMMANDS_SAMPLE;
}

export const VOICE_COMMANDS_INTRO = nb(
  "Pendant la dictée, dites « à la ligne » ou « ouvrez les guillemets » : Sambler écrit la mise en page au lieu des mots. En profil Naturel, en français et en anglais.",
);

export function voiceCommandsIntro(locale: Locale = "fr"): string {
  if (locale === "en") {
    return "While dictating, say “new line” or “open quote”: Sambler writes formatting instead of the words. Works in Natural profile for English and French.";
  }
  return VOICE_COMMANDS_INTRO;
}

export function voiceCommandsSwitchText(
  profile: RenderProfile,
  language: Language,
  locale: Locale = "fr",
): string {
  const en = locale === "en";
  if (profile === "faithful") {
    return en
      ? "Ignored in Faithful mode: spoken commands are written literally."
      : nb("Ignorées en Fidèle : les mots de la commande sont écrits tels quels.");
  }
  if (language !== "french" && language !== "english" && language !== "auto") {
    const name = languageLabel(language, locale);
    return en
      ? `Ignored while dictating in ${name}: voice commands are supported in English and French.`
      : nb(`Ignorées pendant une dictée en ${name.toLowerCase()} : les commandes sont en français et en anglais.`);
  }
  if (language === "english" || (language === "auto" && en)) {
    return en
      ? "Pause briefly before “new line” and “new paragraph”."
      : nb("Marquez une courte pause avant « new line » et « new paragraph ».");
  }
  return en
    ? "Pause briefly before “à la ligne” and “nouveau paragraphe”."
    : nb("Marquez une courte pause avant « à la ligne » et « nouveau paragraphe ».");
}

export const VOICE_COMMANDS_UNSUPPORTED = "Cette version de Sambler ne prend pas encore en charge les commandes de dictée.";
export const VOICE_COMMANDS_LIST_FAILED = "La liste des commandes n’a pas pu être lue.";

export function voiceCommandsUnsupported(locale: Locale = "fr"): string {
  return locale === "en"
    ? "This version of Sambler does not support voice commands yet."
    : VOICE_COMMANDS_UNSUPPORTED;
}

export function voiceCommandsListFailed(locale: Locale = "fr"): string {
  return locale === "en" ? "Could not load the voice commands list." : VOICE_COMMANDS_LIST_FAILED;
}

/** Line breaks need the paste insertion outside the native editors. */
export function lineBreakReminder(typing: boolean, locale: Locale = "fr", os: PlatformOs = "windows"): string {
  const macos = os === "macos";
  const linux = os === "linux";
  if (locale === "en") {
    return typing
      ? macos
        ? "With character-by-character typing (your current setting), multi-line text automatically uses paste insertion (⌘V, clipboard restored)."
        : linux
          ? "Line breaks require paste insertion. With character-by-character typing (your current setting), multi-line text stays in Sambler."
          : "Line breaks require paste insertion. With character-by-character typing (your current setting), multi-line text stays in Sambler, except in Notepad, WordPad, and Word."
      : "Line breaks require paste insertion: this is your current setting.";
  }
  return typing
    ? macos
      ? nb(
          "Avec la frappe caractère par caractère, votre réglage actuel, un texte de plusieurs lignes utilise automatiquement le collage (⌘V, presse-papiers restauré).",
        )
      : linux
        ? nb(
            "Les sauts de ligne demandent l’insertion par collage. Avec la frappe caractère par caractère, votre réglage actuel, un texte de plusieurs lignes reste dans Sambler.",
          )
        : nb(
            "Les sauts de ligne demandent l’insertion par collage. Avec la frappe caractère par caractère, votre réglage actuel, un texte de plusieurs lignes reste dans Sambler, sauf dans le Bloc-notes, WordPad et Word.",
          )
    : nb("Les sauts de ligne demandent l’insertion par collage : c’est votre réglage actuel.");
}

// ------------------------------------------------------------------ per application

export type TriState = "inherit" | "on" | "off";

export function triState(value: boolean | undefined): TriState {
  return value === undefined ? "inherit" : value ? "on" : "off";
}

export function triStateValue(state: TriState): boolean | undefined {
  return state === "inherit" ? undefined : state === "on";
}

/** "Comme le général (avec)" / "Same as global (on)". */
export function inheritLabel(current: string, locale: Locale = "fr"): string {
  return locale === "en" ? `Same as global (${current})` : `Comme le général (${current})`;
}

export function onOff(value: boolean, locale: Locale = "fr"): string {
  if (locale === "en") return value ? "on" : "off";
  return value ? "avec" : "sans";
}

// ------------------------------------------------------------------ Rambler instructions

export const MAX_RAMBLER_INSTRUCTIONS = 500;

export const RAMBLER_INSTRUCTIONS_INTRO = nb(
  "Guidez la mise en forme produite par Rambler (listes à puces, ton professionnel, concision…). Envoyé au début de la dictée, sans clé API supplémentaire. Laissez vide pour le comportement normal.",
);

export function ramblerInstructionsIntro(locale: Locale = "fr"): string {
  if (locale === "en") {
    return "Guide how Rambler formats your dictation (bullet lists, professional tone, conciseness…). Sent at the start of a dictation, with no extra API key. Leave blank for default behavior.";
  }
  return RAMBLER_INSTRUCTIONS_INTRO;
}

export const RAMBLER_INSTRUCTION_PRESETS: { label: string; text: string }[] = [
  {
    label: "Listes à puces propres",
    text: "Lorsque j’énumère plusieurs points, formate-les en liste à puces propre avec des tirets.",
  },
  {
    label: "Ton professionnel",
    text: "Rédige avec un ton professionnel, clair et structuré, en corrigeant la grammaire sans changer le sens.",
  },
  {
    label: "Concis et technique",
    text: "Reste concis et précis. Conserve les termes techniques, noms d’outils et sigles exacts.",
  },
];

export const RAMBLER_INSTRUCTION_PRESETS_EN: { label: string; text: string }[] = [
  {
    label: "Clean bullet lists",
    text: "When I list several items, format them as a clean bulleted list using dashes.",
  },
  {
    label: "Professional tone",
    text: "Write in a clear, structured, professional tone, fixing grammar without changing meaning.",
  },
  {
    label: "Concise & technical",
    text: "Keep it concise and precise. Preserve exact technical terms, tool names, and acronyms.",
  },
];

export function ramblerInstructionPresets(locale: Locale = "fr"): { label: string; text: string }[] {
  return locale === "en" ? RAMBLER_INSTRUCTION_PRESETS_EN : RAMBLER_INSTRUCTION_PRESETS;
}

export type InstructionMode = "inherit" | "none" | "custom";

export function instructionMode(value: string | undefined): InstructionMode {
  if (value === undefined) return "inherit";
  return value.trim().length === 0 ? "none" : "custom";
}

/** One line for a collapsed application: "Fidèle · sans majuscule de phrase" / "Faithful · without sentence capitalization". */
export function appStyleSummary(style: AppStyle, locale: Locale = "fr"): string {
  const en = locale === "en";
  const profiles = profileLabels(locale);
  const parts: string[] = [];
  if (style.profile) parts.push(profiles[style.profile]);
  for (const key of TEXT_OPTION_KEYS) {
    const value = style.text?.[key];
    if (value !== undefined) {
      const prefix = en ? (value ? "with" : "without") : onOff(value, "fr");
      parts.push(`${prefix} ${OPTION_PHRASES[locale][key]}`);
    }
  }
  if (style.ramblerInstructions !== undefined) {
    parts.push(
      style.ramblerInstructions.trim().length > 0
        ? en
          ? "Rambler instructions"
          : "consignes Rambler"
        : en
          ? "no Rambler instructions"
          : "sans consignes Rambler",
    );
  }
  if (parts.length === 0) return en ? "Same as global setting" : "Comme le réglage général";
  const text = parts.join(" · ");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export const APP_STYLES_INTRO = nb(
  "Un style à part pour certaines applications, par exemple Fidèle dans un éditeur de code. Ce qui reste « comme le général » suit les réglages ci-dessus.",
);

export const APP_STYLES_EMPTY = "Toutes les applications suivent le réglage général.";
export const APP_STYLES_UNSUPPORTED = "Cette version de Sambler ne prend pas encore en charge les styles par application.";
export const KNOWN_APPS_EMPTY =
  "Aucune application pour l’instant. Les applications apparaissent ici après vos premières dictées dedans.";
export const KNOWN_APPS_ALL_SET = "Toutes les applications où vous avez dicté ont déjà leur style.";
export const KNOWN_APPS_FAILED = "La liste des applications n’a pas pu être lue.";

/** The native side keeps at most 50 per-application styles. */
export const MAX_APP_STYLES = 50;

export const APP_STYLES_FULL = nb(`${MAX_APP_STYLES} applications au plus : retirez-en une pour en ajouter une autre.`);

export function appStylesCopy(locale: Locale = "fr") {
  if (locale === "en") {
    return {
      intro:
        "Set a dedicated style for specific apps — for example, Faithful in a code editor. Anything left on “same as global” follows the settings above.",
      empty: "All apps follow your global style.",
      unsupported: "This version of Sambler does not support per-app styles yet.",
      knownEmpty: "No apps yet. Apps appear here after your first dictations inside them.",
      knownAllSet: "Every app you have dictated in already has its own style.",
      knownFailed: "Could not load the list of applications.",
      full: `Up to ${MAX_APP_STYLES} apps: remove one before adding another.`,
    } as const;
  }
  return {
    intro: APP_STYLES_INTRO,
    empty: APP_STYLES_EMPTY,
    unsupported: APP_STYLES_UNSUPPORTED,
    knownEmpty: KNOWN_APPS_EMPTY,
    knownAllSet: KNOWN_APPS_ALL_SET,
    knownFailed: KNOWN_APPS_FAILED,
    full: APP_STYLES_FULL,
  } as const;
}
