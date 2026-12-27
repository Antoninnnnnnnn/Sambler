// Catalog of all dictation languages supported by Rambler/Jetson.
// Kept in sync with `Language` in `app/src-tauri/src/model.rs` and `app/src/ipc/contract.ts`.

import type { Locale } from "../i18n/locale";
import type { Language } from "../ipc/contract";

export type LanguageGroup = "primary" | "rambler" | "indic" | "multilingual";

export interface LanguageOption {
  id: Language;
  /** French display name (kept for backwards compatibility). */
  label: string;
  /** English display name. */
  labelEn: string;
  /** Native name shown beside the localized label in the picker. */
  nativeName?: string;
  /** Primary BCP-47 locale sent to Rambler. */
  bcp47: string;
  /** HTML `lang` attribute for dictated text (undefined in automatic mode). */
  htmlLang?: string;
  /** Right-to-left script (Arabic, Urdu, Hebrew). */
  rtl?: boolean;
  group: LanguageGroup;
  /** Short French explanation shown below the language picker. */
  description: string;
  /** Short English explanation shown below the language picker. */
  descriptionEn: string;
  /** Raw recognizer-like sample sentence for the Style preview. */
  sample: string;
}

const FRENCH_SAMPLE = 'je ne pourrai pas venir jeudi à 14 h . "est-ce que mardi vous convient ?"';
const ENGLISH_SAMPLE = "i will not be able to come on thursday at 2 pm . does tuesday work for you ?";

export const LANGUAGE_GROUPS: { id: LanguageGroup; label: string; labelEn: string }[] = [
  { id: "primary", label: "Fréquentes", labelEn: "Common" },
  { id: "rambler", label: "Optimisées par Rambler", labelEn: "Tuned by Rambler" },
  { id: "indic", label: "Langues indiennes (Rambler)", labelEn: "Indian languages (Rambler)" },
  { id: "multilingual", label: "Autres langues (multilingue)", labelEn: "Other languages (multilingual)" },
];

export const LANGUAGES: readonly LanguageOption[] = [
  {
    id: "french",
    label: "Français",
    labelEn: "French",
    nativeName: "Français",
    bcp47: "fr-FR",
    htmlLang: "fr",
    group: "primary",
    description:
      "Reconnaissance et typographie françaises. Gère aussi les termes techniques anglais courants sans déformer l’orthographe.",
    descriptionEn:
      "French speech recognition and typography. Also handles common English technical terms cleanly.",
    sample: FRENCH_SAMPLE,
  },
  {
    id: "auto",
    label: "Automatique (français et anglais)",
    labelEn: "Automatic (French & English)",
    bcp47: "fr-FR + en-US",
    group: "primary",
    description: "Pour alterner des phrases entières en français et en anglais dans la même dictée.",
    descriptionEn: "Switch seamlessly between full French and English sentences in the same dictation.",
    sample: FRENCH_SAMPLE,
  },
  {
    id: "english",
    label: "Anglais",
    labelEn: "English",
    nativeName: "English",
    bcp47: "en-US",
    htmlLang: "en",
    group: "primary",
    description: "Reconnaissance, ponctuation et commandes vocales anglaises à chaque dictée.",
    descriptionEn: "English speech recognition, punctuation, and voice commands on every dictation.",
    sample: ENGLISH_SAMPLE,
  },
  // Officially tuned Rambler languages (Google Gboard Rambler)
  {
    id: "german",
    label: "Allemand",
    labelEn: "German",
    nativeName: "Deutsch",
    bcp47: "de-DE",
    htmlLang: "de",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (de-DE).",
    descriptionEn: "Officially tuned by Rambler (de-DE).",
    sample: "ich kann am donnerstag um 14 uhr nicht kommen passt dir dienstag",
  },
  {
    id: "arabic",
    label: "Arabe",
    labelEn: "Arabic",
    nativeName: "العربية",
    bcp47: "ar-SA",
    htmlLang: "ar",
    rtl: true,
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (ar-SA).",
    descriptionEn: "Officially tuned by Rambler (ar-SA).",
    sample: "لن أتمكن من الحضور يوم الخميس الساعة الثانية هل يناسبك يوم الثلاثاء",
  },
  {
    id: "korean",
    label: "Coréen",
    labelEn: "Korean",
    nativeName: "한국어",
    bcp47: "ko-KR",
    htmlLang: "ko",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (ko-KR).",
    descriptionEn: "Officially tuned by Rambler (ko-KR).",
    sample: "목요일 오후 2시에는 참석하기 어렵습니다 화요일은 괜찮으신가요",
  },
  {
    id: "spanish",
    label: "Espagnol",
    labelEn: "Spanish",
    nativeName: "Español",
    bcp47: "es-ES",
    htmlLang: "es",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (es-ES).",
    descriptionEn: "Officially tuned by Rambler (es-ES).",
    sample: "no podré venir el jueves a las 14 h te viene bien el martes",
  },
  {
    id: "hindi",
    label: "Hindi",
    labelEn: "Hindi",
    nativeName: "हिन्दी",
    bcp47: "hi-IN",
    htmlLang: "hi",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (hi-IN).",
    descriptionEn: "Officially tuned by Rambler (hi-IN).",
    sample: "मैं गुरुवार को दोपहर दो बजे नहीं आ पाऊंगा क्या मंगलवार ठीक रहेगा",
  },
  {
    id: "italian",
    label: "Italien",
    labelEn: "Italian",
    nativeName: "Italiano",
    bcp47: "it-IT",
    htmlLang: "it",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (it-IT).",
    descriptionEn: "Officially tuned by Rambler (it-IT).",
    sample: "non potrò venire giovedì alle 14 martedì ti va bene",
  },
  {
    id: "japanese",
    label: "Japonais",
    labelEn: "Japanese",
    nativeName: "日本語",
    bcp47: "ja-JP",
    htmlLang: "ja",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (ja-JP).",
    descriptionEn: "Officially tuned by Rambler (ja-JP).",
    sample: "木曜日の14時は伺えません火曜日はいかがでしょうか",
  },
  {
    id: "portuguese",
    label: "Portugais",
    labelEn: "Portuguese",
    nativeName: "Português",
    bcp47: "pt-BR",
    htmlLang: "pt",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (pt-BR).",
    descriptionEn: "Officially tuned by Rambler (pt-BR).",
    sample: "não vou poder ir na quinta-feira às 14h terça-feira funciona para você",
  },
  {
    id: "russian",
    label: "Russe",
    labelEn: "Russian",
    nativeName: "Русский",
    bcp47: "ru-RU",
    htmlLang: "ru",
    group: "rambler",
    description: "Langue officiellement optimisée par Rambler (ru-RU).",
    descriptionEn: "Officially tuned by Rambler (ru-RU).",
    sample: "я не смогу прийти в четверг в 14 часов вам подойдет вторник",
  },
  // Supported Indian languages (Rambler / Gboard)
  {
    id: "bengali",
    label: "Bengali",
    labelEn: "Bengali",
    nativeName: "বাংলা",
    bcp47: "bn-IN",
    htmlLang: "bn",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (bn-IN).",
    descriptionEn: "Indian language supported by Rambler (bn-IN).",
    sample: "আমি বৃহস্পতিবার দুপুর দুটোয় আসতে পারব না মঙ্গলবার কি ঠিক হবে",
  },
  {
    id: "gujarati",
    label: "Gujarati",
    labelEn: "Gujarati",
    nativeName: "ગુજરાતી",
    bcp47: "gu-IN",
    htmlLang: "gu",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (gu-IN).",
    descriptionEn: "Indian language supported by Rambler (gu-IN).",
    sample: "હું ગુરુવારે બપોરે બે વાગ્યે આવી શકીશ નહીં શું મંગળવાર યોગ્ય રહેશે",
  },
  {
    id: "kannada",
    label: "Kannada",
    labelEn: "Kannada",
    nativeName: "ಕನ್ನಡ",
    bcp47: "kn-IN",
    htmlLang: "kn",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (kn-IN).",
    descriptionEn: "Indian language supported by Rambler (kn-IN).",
    sample: "ನಾನು ಗುರುವಾರ ಮಧ್ಯಾಹ್ನ ಎರಡು ಗಂಟೆಗೆ ಬರಲು ಸಾಧ್ಯವಿಲ್ಲ ಮಂಗಳವಾರ ಸರಿಹೋಗುತ್ತದೆಯೇ",
  },
  {
    id: "malayalam",
    label: "Malayalam",
    labelEn: "Malayalam",
    nativeName: "മലയാളം",
    bcp47: "ml-IN",
    htmlLang: "ml",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (ml-IN).",
    descriptionEn: "Indian language supported by Rambler (ml-IN).",
    sample: "വ്യാഴാഴ്ച ഉച്ചയ്ക്ക് രണ്ടു മണിക്ക് എനിക്ക് വരാൻ കഴിയില്ല ചൊവ്വാഴ്ച സൗകര്യമാണോ",
  },
  {
    id: "marathi",
    label: "Marathi",
    labelEn: "Marathi",
    nativeName: "मराठी",
    bcp47: "mr-IN",
    htmlLang: "mr",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (mr-IN).",
    descriptionEn: "Indian language supported by Rambler (mr-IN).",
    sample: "मी गुरुवारी दुपारी दोन वाजता येऊ शकणार नाही मंगळवार चालेल का",
  },
  {
    id: "urdu",
    label: "Ourdou",
    labelEn: "Urdu",
    nativeName: "اردو",
    bcp47: "ur-IN",
    htmlLang: "ur",
    rtl: true,
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (ur-IN).",
    descriptionEn: "Indian language supported by Rambler (ur-IN).",
    sample: "میں جمعرات کو دوپہر دو بجے نہیں آ سکوں گا کیا منگل مناسب رہے گا",
  },
  {
    id: "punjabi",
    label: "Pendjabi",
    labelEn: "Punjabi",
    nativeName: "ਪੰਜਾਬੀ",
    bcp47: "pa-IN",
    htmlLang: "pa",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (pa-IN).",
    descriptionEn: "Indian language supported by Rambler (pa-IN).",
    sample: "ਮੈਂ ਵੀਰਵਾਰ ਨੂੰ ਦੁਪਹਿਰ ਦੋ ਵਜੇ ਨਹੀਂ ਆ ਸਕਾਂਗਾ ਕੀ ਮੰਗਲਵਾਰ ਠੀਕ ਰਹੇਗਾ",
  },
  {
    id: "tamil",
    label: "Tamoul",
    labelEn: "Tamil",
    nativeName: "தமிழ்",
    bcp47: "ta-IN",
    htmlLang: "ta",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (ta-IN).",
    descriptionEn: "Indian language supported by Rambler (ta-IN).",
    sample: "வியாழக்கிழமை மதியம் இரண்டு மணிக்கு என்னால் வர முடியாது செவ்வாய்க்கிழமை சரியாகுமா",
  },
  {
    id: "telugu",
    label: "Télougou",
    labelEn: "Telugu",
    nativeName: "తెలుగు",
    bcp47: "te-IN",
    htmlLang: "te",
    group: "indic",
    description: "Langue indienne prise en charge par Rambler (te-IN).",
    descriptionEn: "Indian language supported by Rambler (te-IN).",
    sample: "నేను గురువారం మధ్యాహ్నం రెండు గంటలకు రాలేను మంగళవారం సరిపోతుందా",
  },
  // Additional languages via Rambler's multilingual Gemini backend
  {
    id: "catalan",
    label: "Catalan",
    labelEn: "Catalan",
    nativeName: "Català",
    bcp47: "ca-ES",
    htmlLang: "ca",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (ca-ES).",
    descriptionEn: "Supported through Rambler’s multilingual mode (ca-ES).",
    sample: "no podré venir dijous a les 14 h et va bé dimarts",
  },
  {
    id: "chinese-simplified",
    label: "Chinois simplifié",
    labelEn: "Chinese (Simplified)",
    nativeName: "简体中文",
    bcp47: "zh-CN",
    htmlLang: "zh-Hans",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (zh-CN).",
    descriptionEn: "Supported through Rambler’s multilingual mode (zh-CN).",
    sample: "我周四下午两点来不了周二方便吗",
  },
  {
    id: "chinese-traditional",
    label: "Chinois traditionnel",
    labelEn: "Chinese (Traditional)",
    nativeName: "繁體中文",
    bcp47: "zh-TW",
    htmlLang: "zh-Hant",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (zh-TW).",
    descriptionEn: "Supported through Rambler’s multilingual mode (zh-TW).",
    sample: "我週四下午兩點沒辦法來週二方便嗎",
  },
  {
    id: "danish",
    label: "Danois",
    labelEn: "Danish",
    nativeName: "Dansk",
    bcp47: "da-DK",
    htmlLang: "da",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (da-DK).",
    descriptionEn: "Supported through Rambler’s multilingual mode (da-DK).",
    sample: "jeg kan ikke komme torsdag kl 14 passer tirsdag dig",
  },
  {
    id: "finnish",
    label: "Finnois",
    labelEn: "Finnish",
    nativeName: "Suomi",
    bcp47: "fi-FI",
    htmlLang: "fi",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (fi-FI).",
    descriptionEn: "Supported through Rambler’s multilingual mode (fi-FI).",
    sample: "en pääse tulemaan torstaina kello 14 sopiiko tiistai",
  },
  {
    id: "greek",
    label: "Grec",
    labelEn: "Greek",
    nativeName: "Ελληνικά",
    bcp47: "el-GR",
    htmlLang: "el",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (el-GR).",
    descriptionEn: "Supported through Rambler’s multilingual mode (el-GR).",
    sample: "δεν θα μπορέσω να έρθω την πέμπτη στις 2 σας βολεύει η τρίτη",
  },
  {
    id: "hebrew",
    label: "Hébreu",
    labelEn: "Hebrew",
    nativeName: "עברית",
    bcp47: "he-IL",
    htmlLang: "he",
    rtl: true,
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (he-IL).",
    descriptionEn: "Supported through Rambler’s multilingual mode (he-IL).",
    sample: "לא אוכל להגיע ביום חמישי בשעה שתיים האם יום שלישי מתאים לך",
  },
  {
    id: "hungarian",
    label: "Hongrois",
    labelEn: "Hungarian",
    nativeName: "Magyar",
    bcp47: "hu-HU",
    htmlLang: "hu",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (hu-HU).",
    descriptionEn: "Supported through Rambler’s multilingual mode (hu-HU).",
    sample: "nem tudok eljönni csütörtökön 14 órakor jó lenne a kedd",
  },
  {
    id: "indonesian",
    label: "Indonésien",
    labelEn: "Indonesian",
    nativeName: "Bahasa Indonesia",
    bcp47: "id-ID",
    htmlLang: "id",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (id-ID).",
    descriptionEn: "Supported through Rambler’s multilingual mode (id-ID).",
    sample: "saya tidak bisa datang hari kamis jam 2 apakah hari selasa cocok",
  },
  {
    id: "dutch",
    label: "Néerlandais",
    labelEn: "Dutch",
    nativeName: "Nederlands",
    bcp47: "nl-NL",
    htmlLang: "nl",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (nl-NL).",
    descriptionEn: "Supported through Rambler’s multilingual mode (nl-NL).",
    sample: "ik kan donderdag om 14 uur niet komen komt dinsdag je uit",
  },
  {
    id: "norwegian",
    label: "Norvégien",
    labelEn: "Norwegian",
    nativeName: "Norsk",
    bcp47: "nb-NO",
    htmlLang: "nb",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (nb-NO).",
    descriptionEn: "Supported through Rambler’s multilingual mode (nb-NO).",
    sample: "jeg kan ikke komme torsdag klokken 14 passer tirsdag for deg",
  },
  {
    id: "polish",
    label: "Polonais",
    labelEn: "Polish",
    nativeName: "Polski",
    bcp47: "pl-PL",
    htmlLang: "pl",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (pl-PL).",
    descriptionEn: "Supported through Rambler’s multilingual mode (pl-PL).",
    sample: "nie będę mógł przyjść w czwartek o 14 czy wtorek ci pasuje",
  },
  {
    id: "romanian",
    label: "Roumain",
    labelEn: "Romanian",
    nativeName: "Română",
    bcp47: "ro-RO",
    htmlLang: "ro",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (ro-RO).",
    descriptionEn: "Supported through Rambler’s multilingual mode (ro-RO).",
    sample: "nu voi putea veni joi la ora 14 vă convine marți",
  },
  {
    id: "swedish",
    label: "Suédois",
    labelEn: "Swedish",
    nativeName: "Svenska",
    bcp47: "sv-SE",
    htmlLang: "sv",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (sv-SE).",
    descriptionEn: "Supported through Rambler’s multilingual mode (sv-SE).",
    sample: "jag kan inte komma på torsdag klockan 14 passar tisdag för dig",
  },
  {
    id: "czech",
    label: "Tchèque",
    labelEn: "Czech",
    nativeName: "Čeština",
    bcp47: "cs-CZ",
    htmlLang: "cs",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (cs-CZ).",
    descriptionEn: "Supported through Rambler’s multilingual mode (cs-CZ).",
    sample: "ve čtvrtek ve 14 hodin nebudu moci přijít hodí se vám úterý",
  },
  {
    id: "thai",
    label: "Thaï",
    labelEn: "Thai",
    nativeName: "ไทย",
    bcp47: "th-TH",
    htmlLang: "th",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (th-TH).",
    descriptionEn: "Supported through Rambler’s multilingual mode (th-TH).",
    sample: "วันพฤหัสบดีบ่ายสองโมงฉันไปไม่ได้วันอังคารสะดวกไหม",
  },
  {
    id: "turkish",
    label: "Turc",
    labelEn: "Turkish",
    nativeName: "Türkçe",
    bcp47: "tr-TR",
    htmlLang: "tr",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (tr-TR).",
    descriptionEn: "Supported through Rambler’s multilingual mode (tr-TR).",
    sample: "perşembe saat 14te gelemeyeceğim salı günü uygun mu",
  },
  {
    id: "ukrainian",
    label: "Ukrainien",
    labelEn: "Ukrainian",
    nativeName: "Українська",
    bcp47: "uk-UA",
    htmlLang: "uk",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (uk-UA).",
    descriptionEn: "Supported through Rambler’s multilingual mode (uk-UA).",
    sample: "я не зможу прийти в четвер о 14 годині чи підійде вам вівторок",
  },
  {
    id: "vietnamese",
    label: "Vietnamien",
    labelEn: "Vietnamese",
    nativeName: "Tiếng Việt",
    bcp47: "vi-VN",
    htmlLang: "vi",
    group: "multilingual",
    description: "Prise en charge via le mode multilingue de Rambler (vi-VN).",
    descriptionEn: "Supported through Rambler’s multilingual mode (vi-VN).",
    sample: "tôi không thể đến vào thứ năm lúc 14 giờ thứ ba có tiện cho bạn không",
  },
];

export const LANGUAGE_BY_ID: Record<Language, LanguageOption> = Object.fromEntries(
  LANGUAGES.map((item) => [item.id, item]),
) as Record<Language, LanguageOption>;

/** 1-click quick-pick pills shown above the full language selector. */
export const QUICK_LANGUAGES: readonly { id: Language; shortLabel: string; shortLabelEn: string }[] = [
  { id: "french", shortLabel: "Français", shortLabelEn: "French" },
  { id: "auto", shortLabel: "Auto (FR / EN)", shortLabelEn: "Auto (FR / EN)" },
  { id: "english", shortLabel: "Anglais", shortLabelEn: "English" },
  { id: "spanish", shortLabel: "Espagnol", shortLabelEn: "Spanish" },
  { id: "german", shortLabel: "Allemand", shortLabelEn: "German" },
  { id: "italian", shortLabel: "Italien", shortLabelEn: "Italian" },
  { id: "portuguese", shortLabel: "Portugais", shortLabelEn: "Portuguese" },
  { id: "arabic", shortLabel: "Arabe", shortLabelEn: "Arabic" },
  { id: "japanese", shortLabel: "Japonais", shortLabelEn: "Japanese" },
];

export const LANGUAGE_LABELS: Record<Language, string> = Object.fromEntries(
  LANGUAGES.map((item) => [item.id, item.id === "auto" ? "Automatique" : item.label]),
) as Record<Language, string>;

export const LANGUAGE_LABELS_EN: Record<Language, string> = Object.fromEntries(
  LANGUAGES.map((item) => [item.id, item.id === "auto" ? "Automatic" : item.labelEn]),
) as Record<Language, string>;

export const PREVIEW_SAMPLES: Record<Language, string> = Object.fromEntries(
  LANGUAGES.map((item) => [item.id, item.sample]),
) as Record<Language, string>;

export function languageOption(language: Language): LanguageOption {
  return LANGUAGE_BY_ID[language] ?? LANGUAGE_BY_ID.french;
}

export function languageLabel(language: Language, locale: Locale = "fr"): string {
  const opt = languageOption(language);
  return locale === "en" ? opt.labelEn : opt.label;
}

export function languageShortLabel(language: Language, locale: Locale = "fr"): string {
  return locale === "en" ? LANGUAGE_LABELS_EN[language] : LANGUAGE_LABELS[language];
}

export function languageDescription(language: Language, locale: Locale = "fr"): string {
  const opt = languageOption(language);
  return locale === "en" ? opt.descriptionEn : opt.description;
}

export function previewSample(language: Language, locale: Locale = "fr"): string {
  if (language === "auto") return locale === "en" ? ENGLISH_SAMPLE : FRENCH_SAMPLE;
  return languageOption(language).sample;
}

export function languageGroupLabel(group: LanguageGroup, locale: Locale = "fr"): string {
  const entry = LANGUAGE_GROUPS.find((g) => g.id === group);
  if (!entry) return group;
  return locale === "en" ? entry.labelEn : entry.label;
}

/** Format an option label inside the native `<select>`: "Spanish — Español". */
export function selectOptionLabel(option: LanguageOption, locale: Locale = "fr"): string {
  if (locale === "en") {
    if (option.id === "english") return "English (recommended)";
    if (!option.nativeName || option.nativeName === option.labelEn) return option.labelEn;
    return `${option.labelEn} — ${option.nativeName}`;
  }
  if (option.id === "french") return "Français (recommandé)";
  if (!option.nativeName || option.nativeName === option.label) return option.label;
  return `${option.label} — ${option.nativeName}`;
}

/** Quick-pick pills ordered for the active interface language (English first in EN). */
export function quickLanguages(locale: Locale = "fr"): readonly { id: Language; label: string }[] {
  const list =
    locale === "en"
      ? [
          QUICK_LANGUAGES[2], // English
          QUICK_LANGUAGES[1], // Auto
          QUICK_LANGUAGES[0], // French
          ...QUICK_LANGUAGES.slice(3),
        ]
      : QUICK_LANGUAGES;
  return list.map((item) => ({
    id: item.id,
    label: locale === "en" ? item.shortLabelEn : item.shortLabel,
  }));
}
