// DEV PREVIEW ONLY: simulated per-application identities and spoken layout
// commands (milestone 5). Never part of a production build.

import type { Locale } from "../i18n/locale";
import type { AppIdentity, Language, Settings, VoiceCommand } from "../ipc/contract";

export const PREVIEW_APPS: AppIdentity[] = [
  { id: "winword", name: "Word" },
  { id: "brave", name: "Brave" },
  { id: "discord", name: "Discord" },
  { id: "code", name: "Visual Studio Code" },
  { id: "outlook", name: "Outlook" },
  { id: "slack", name: "Slack" },
  { id: "notepad", name: "Bloc-notes" },
];

export const PREVIEW_APPS_EN: AppIdentity[] = [
  { id: "winword", name: "Word" },
  { id: "brave", name: "Brave" },
  { id: "discord", name: "Discord" },
  { id: "code", name: "Visual Studio Code" },
  { id: "outlook", name: "Outlook" },
  { id: "slack", name: "Slack" },
  { id: "notepad", name: "Notepad" },
];

/** Same list as the native French catalog (src-tauri/src/text/voice.rs). */
export const PREVIEW_VOICE_COMMANDS: VoiceCommand[] = [
  { spoken: "à la ligne", result: "↵", description: "Saut de ligne, avec une pause ou en début de phrase." },
  { spoken: "nouvelle ligne", result: "↵", description: "Saut de ligne, avec une pause ou en début de phrase." },
  { spoken: "nouveau paragraphe", result: "↵↵", description: "Deux sauts de ligne, avec une pause ou en début de phrase." },
  { spoken: "ouvrez les guillemets", result: "«", description: "Ouvre les guillemets français." },
  { spoken: "fermez les guillemets", result: "»", description: "Ferme les guillemets français." },
  { spoken: "ouvrez la parenthèse", result: "(", description: "Ouvre une parenthèse." },
  { spoken: "fermez la parenthèse", result: ")", description: "Ferme une parenthèse." },
];

/** English voice commands catalog matching the native Rust commands. */
export const PREVIEW_VOICE_COMMANDS_EN: VoiceCommand[] = [
  { spoken: "new line", result: "↵", description: "Line break (also: next line, line break)." },
  { spoken: "period new line", result: ".↵", description: "Period followed by a line break (also: full stop new line)." },
  { spoken: "new paragraph", result: "↵↵", description: "Two line breaks (also: next paragraph)." },
  { spoken: "open quote", result: '"', description: "Opens quotation marks (also: open quotes)." },
  { spoken: "close quote", result: '"', description: "Closes quotation marks (also: close quotes)." },
  { spoken: "open parenthesis", result: "(", description: "Opens a parenthesis (also: open paren)." },
  { spoken: "close parenthesis", result: ")", description: "Closes a parenthesis (also: close paren)." },
];

const LAYOUT_FR: [RegExp, string][] = [
  [/\.?,?\s*\bpoint à la ligne\b,?\s*/gi, ".\n"],
  [/,?\s*(?:retour à la ligne|saut de ligne|à la ligne|nouvelle ligne)\b,?\s*/gi, "\n"],
  [/,?\s*\bnouveau paragraphe\b,?\s*/gi, "\n\n"],
  [/\s*\bouvr(?:ez|e) les guillemets\b\s*/gi, " « "],
  [/\s*\bferm(?:ez|e) les guillemets\b/gi, " »"],
  [/\s*\bouvr(?:ez|e) la parenthèse\b\s*/gi, " ("],
  [/\s*\bferm(?:ez|e) la parenthèse\b/gi, ")"],
];

const LAYOUT_EN: [RegExp, string][] = [
  [/\.?,?\s*\b(?:period|full stop) new line\b,?\s*/gi, ".\n"],
  [/,?\s*\b(?:new line|next line|line break)\b,?\s*/gi, "\n"],
  [/,?\s*\b(?:new paragraph|next paragraph)\b,?\s*/gi, "\n\n"],
  [/\s*\bopen quotes?\b\s*/gi, ' "'],
  [/\s*\bclose quotes?\b/gi, '"'],
  [/\s*\bopen paren(?:thesis)?\b\s*/gi, " ("],
  [/\s*\bclose paren(?:thesis)?\b/gi, ")"],
];

/**
 * The language a take is rendered in. In automatic mode, a rough stand-in for
 * the native guess: English function words against French ones.
 */
export function previewLanguage(sample: string, settings: Settings): Language {
  if (settings.language !== "auto") return settings.language;
  const words = sample.toLowerCase().match(/[\p{L}']+/gu) ?? [];
  const count = (list: string[]) => words.filter((word) => list.includes(word)).length;
  const english = count(["the", "and", "is", "to", "you", "i", "it", "on", "at", "for", "will", "does", "be", "not"]);
  const french = count(["le", "la", "les", "de", "et", "je", "vous", "pas", "ne", "à", "est", "que", "un", "une"]);
  return english > french ? "english" : "french";
}

/**
 * A rough stand-in for the native commands, applied to the sample before the
 * preview's light rules: Natural profile and French/English, like the native side.
 */
export function previewVoiceCommands(sample: string, settings: Settings): string {
  if (settings.profile !== "natural" || !settings.text.voiceCommands) return sample;
  const lang = previewLanguage(sample, settings);
  if (lang !== "french" && lang !== "english") return sample;
  const rules = lang === "english" ? LAYOUT_EN : LAYOUT_FR;
  let out = sample;
  for (const [pattern, text] of rules) out = out.replace(pattern, text);
  out = out.replace(/^ +| +$/gm, "");
  return settings.text.sentenceCase ? out.replace(/(^|\n)(\p{L})/gu, (_m, p: string, c: string) => p + c.toUpperCase()) : out;
}

export function createPreviewApps(
  getLocale: () => Locale = () => "fr",
  getDictationLanguage: () => Language = () => "french",
) {
  return {
    get_known_apps: () => structuredClone(getLocale() === "en" ? PREVIEW_APPS_EN : PREVIEW_APPS),
    get_voice_commands: (args?: Record<string, unknown>) => {
      const requested = (args?.language as Language | undefined) ?? getDictationLanguage();
      const useEnglish = requested === "english" || (getLocale() === "en" && requested !== "french");
      return structuredClone(useEnglish ? PREVIEW_VOICE_COMMANDS_EN : PREVIEW_VOICE_COMMANDS);
    },
  };
}
