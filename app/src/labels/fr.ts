// Localized copy (French & English) for every text-free value of the
// contract. Nothing here ever receives dictated text: inputs are UiState
// fields, enums and settings.

import type { Locale } from "../i18n/locale";
import type {
  AccessSource,
  Availability,
  ClipboardError,
  CommandError,
  InterruptReason,
  KeptReason,
  MicError,
  NotWrittenReason,
  PlatformOs,
  RefusalReason,
  TakeOutcome,
  TargetChange,
  UiState,
  UnavailableReason,
  UncertainReason,
} from "../ipc/contract";
import { formatShortcut, type ShortcutRejection } from "../lib/shortcut";

// ------------------------------------------------------------------ status

/** Icon shape of a status: the state is never conveyed by color alone. */
export type StatusShape =
  | "available"
  | "connecting"
  | "preparing"
  | "listening"
  | "finalizing"
  | "unavailable"
  | "setup";

export interface StatusView {
  shape: StatusShape;
  label: string;
  hint: string;
}

export const PHASE_LABELS = {
  idle: "Disponible",
  preparing: "Préparation",
  listening: "Écoute",
  finalizing: "Traitement",
} as const;

export const PHASE_LABELS_BY_LOCALE = {
  fr: PHASE_LABELS,
  en: {
    idle: "Ready",
    preparing: "Preparing",
    listening: "Listening",
    finalizing: "Processing",
  },
} as const;

export function phaseLabels(locale: Locale = "fr") {
  return PHASE_LABELS_BY_LOCALE[locale];
}

export function unavailableReasonText(
  reason: UnavailableReason,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const macos = os === "macos";
  if (locale === "en") {
    switch (reason) {
      case "network":
        return macos
          ? "The service is unreachable. Check this Mac’s Internet connection."
          : "The service is unreachable. Check this PC’s Internet connection.";
      case "access-refused":
        return "The service refused access. Check your Rambler access settings.";
      case "throttled":
        return "The service is temporarily limiting requests. Try again in a moment.";
      case "invalid-access":
        return "The Rambler access details are incomplete or malformed.";
      case "service":
        return "The Rambler service is not responding properly right now.";
    }
  }
  switch (reason) {
    case "network":
      return macos
        ? "Le service est injoignable. Vérifiez la connexion Internet de ce Mac."
        : "Le service est injoignable. Vérifiez la connexion Internet de ce PC.";
    case "access-refused":
      return "Le service a refusé l’accès. Vérifiez les données d’accès à Rambler.";
    case "throttled":
      return "Le service limite temporairement les demandes. Réessayez dans quelques instants.";
    case "invalid-access":
      return "Les données d’accès à Rambler sont incomplètes ou mal formées.";
    case "service":
      return "Le service Rambler ne répond pas correctement pour le moment.";
  }
}

/** Greeting by time of day ("Bonjour"/"Bonsoir" in French, "Good morning/afternoon/evening" in English). */
export function greeting(date = new Date(), locale: Locale = "fr"): string {
  const hour = date.getHours();
  if (locale === "en") {
    if (hour >= 18 || hour < 5) return "Good evening";
    if (hour < 12) return "Good morning";
    return "Good afternoon";
  }
  return hour >= 18 || hour < 5 ? "Bonsoir" : "Bonjour";
}

export function startHint(
  gesture: UiState["gesture"],
  shortcut: string,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const keys = formatShortcut(shortcut, locale, os);
  if (locale === "en") {
    switch (gesture) {
      case "hold":
        return `In any app, hold ${keys}, speak, and release.`;
      case "toggle":
        return `In any app, press ${keys} to start and press again to finish.`;
      case "smart":
        return `In any app, hold ${keys} to speak or tap briefly for hands-free mode.`;
    }
  }
  switch (gesture) {
    case "hold":
      return `Dans n’importe quelle application, maintenez ${keys}, parlez, relâchez.`;
    case "toggle":
      return `Dans n’importe quelle application, appuyez sur ${keys} pour commencer et pour terminer.`;
    case "smart":
      return `Dans n’importe quelle application, maintenez ${keys} pour parler ou appuyez brièvement pour le mode mains libres.`;
  }
}

export function stopHint(
  gesture: UiState["gesture"],
  shortcut: string,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const keys = formatShortcut(shortcut, locale, os);
  if (locale === "en") {
    switch (gesture) {
      case "hold":
        return `Speak now, then release ${keys}.`;
      case "toggle":
        return `Speak now, then press ${keys} again.`;
      case "smart":
        return `Speak now, then release ${keys} or press again to finish.`;
    }
  }
  switch (gesture) {
    case "hold":
      return `Parlez maintenant, puis relâchez ${keys}.`;
    case "toggle":
      return `Parlez maintenant, puis appuyez de nouveau sur ${keys}.`;
    case "smart":
      return `Parlez maintenant, puis relâchez ${keys} ou appuyez de nouveau pour terminer.`;
  }
}

export function describeStatus(state: UiState, locale: Locale = "fr", os: PlatformOs = "windows"): StatusView {
  const phases = phaseLabels(locale);
  const en = locale === "en";
  switch (state.phase.kind) {
    case "preparing":
      return {
        shape: "preparing",
        label: phases.preparing,
        hint: en
          ? "Opening the microphone. Wait for “Listening” before speaking."
          : "Ouverture du micro. Attendez le signal « Écoute » avant de parler.",
      };
    case "listening":
      return {
        shape: "listening",
        label: phases.listening,
        hint:
          state.destination === "sambler"
            ? en
              ? "Speak now, then choose “Finish”."
              : "Parlez maintenant, puis choisissez « Terminer »."
            : stopHint(state.gesture, state.shortcut, locale, os),
      };
    case "finalizing":
      return {
        shape: "finalizing",
        label: phases.finalizing,
        hint: en
          ? "Rambler is finishing the transcription. Your text will arrive in a moment."
          : "Rambler termine la transcription. Le résultat arrive dans un instant.",
      };
    case "idle":
      return describeAvailability(state, locale, os);
  }
}

function describeAvailability(state: UiState, locale: Locale, os: PlatformOs): StatusView {
  const phases = phaseLabels(locale);
  const en = locale === "en";
  const availability = state.availability;
  switch (availability.kind) {
    case "ready":
      return {
        shape: "available",
        label: phases.idle,
        hint: startHint(state.gesture, state.shortcut, locale, os),
      };
    case "connecting":
      return {
        shape: "connecting",
        label: en ? "Connecting to Rambler" : "Connexion à Rambler",
        hint: en ? "Dictation will be ready in a moment." : "La dictée sera disponible dans un instant.",
      };
    case "needs-consent":
      return {
        shape: "setup",
        label: en ? "Dictation not enabled" : "Dictée non activée",
        hint: en
          ? "Nothing is sent to Google until dictation is enabled."
          : "Rien n’est envoyé à Google tant que la dictée n’est pas activée.",
      };
    case "needs-access":
      return {
        shape: "setup",
        label: en ? "Rambler access required" : "Accès à Rambler requis",
        hint: en
          ? "The dictation microphone stays closed. The mic test and settings remain available."
          : "Le micro de dictée reste fermé. Le test du micro et les réglages restent utilisables.",
      };
    case "unavailable":
      return {
        shape: "unavailable",
        label: en ? "Dictation unavailable" : "Dictée indisponible",
        hint: en
          ? "The dictation microphone stays closed until the service comes back."
          : "Le micro de dictée reste fermé jusqu’au retour du service.",
      };
  }
}

/** Is a take in progress (Terminer / Annuler apply)? */
export function isTakeActive(state: UiState): boolean {
  return state.phase.kind !== "idle" && state.take !== null;
}

export function canStartTake(availability: Availability): boolean {
  return availability.kind === "ready" || availability.kind === "connecting";
}

/** Consent is the first availability check of the controller. */
export function hasConsent(availability: Availability): boolean {
  return availability.kind !== "needs-consent";
}

// ------------------------------------------------------------------ outcomes

export type Tone = "success" | "info" | "warning" | "error";

export type OutcomeAction =
  | "open-recents"
  | "dictate-in-sambler"
  | "open-mic-privacy"
  | "enable-dictation"
  | "configure-access"
  | "retry";

export interface OutcomeView {
  tone: Tone;
  title: string;
  detail?: string;
  actions: OutcomeAction[];
}

export function micErrorText(error: MicError, locale: Locale = "fr", os: PlatformOs = "windows"): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    switch (error.kind) {
      case "no-input":
        return macos ? "No microphone is connected to this Mac." : "No microphone is connected to this PC.";
      case "not-found":
        return "The selected microphone could not be found. Choose another one in Settings.";
      case "access-denied":
        return macos
          ? "macOS is blocking microphone access. Check System Settings → Privacy & Security → Microphone."
          : linux
            ? "The system is blocking microphone access."
            : "Windows is blocking microphone access for desktop apps.";
      case "unsupported-format":
        return `This microphone’s audio format is not supported (${error.format}). Choose another microphone.`;
      case "open-timeout":
        return "The microphone did not start in time.";
      case "disconnected":
        return "The microphone was unplugged or disabled.";
      case "other":
        return "The microphone encountered an error.";
    }
  }
  switch (error.kind) {
    case "no-input":
      return macos ? "Aucun micro n’est branché sur ce Mac." : "Aucun micro n’est branché sur ce PC.";
    case "not-found":
      return "Le micro choisi est introuvable. Choisissez-en un autre dans les réglages.";
    case "access-denied":
      return macos
        ? "macOS bloque l’accès au micro. Vérifiez Réglages Système → Confidentialité et sécurité → Micro."
        : linux
          ? "Le système bloque l’accès au micro."
          : "Windows bloque l’accès au micro pour les applications de bureau.";
    case "unsupported-format":
      return `Le format de ce micro n’est pas pris en charge (${error.format}). Choisissez un autre micro.`;
    case "open-timeout":
      return "Le micro n’a pas démarré à temps.";
    case "disconnected":
      return "Le micro a été débranché ou désactivé.";
    case "other":
      return "Le micro a rencontré une erreur.";
  }
}

export function targetChangeText(change: TargetChange, locale: Locale = "fr"): string {
  if (locale === "en") {
    switch (change) {
      case "focus-moved":
        return "When dictation ended, the cursor was no longer in the starting field.";
      case "selection-changed":
        return "The selection in the field changed during dictation.";
      case "window-gone":
        return "The starting window was closed.";
      case "protected":
        return "A protected (password) field took focus: the microphone was cut off.";
      case "unknown":
        return "The starting field changed.";
    }
  }
  switch (change) {
    case "focus-moved":
      return "À la fin de la dictée, le curseur n’était plus dans le champ de départ.";
    case "selection-changed":
      return "La sélection a changé dans le champ pendant la dictée.";
    case "window-gone":
      return "La fenêtre de départ a été fermée.";
    case "protected":
      return "Un champ protégé (mot de passe) a pris le focus : le micro a été coupé.";
    case "unknown":
      return "Le champ de départ a changé.";
  }
}

export function notWrittenText(reason: NotWrittenReason, locale: Locale = "fr", os: PlatformOs = "windows"): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    switch (reason) {
      case "target-changed":
        return "The field changed right before writing: nothing was inserted.";
      case "modifiers-held":
        return macos
          ? "A modifier key (Control, Shift, Option, or Command) was still held down: nothing was typed, and your text is waiting here."
          : linux
            ? "A modifier key (Ctrl, Shift, Alt, or Super) was still held down: nothing was typed, and your text is waiting here."
            : "A modifier key (Ctrl, Shift, Alt, or Windows) was still held down: nothing was typed, and your text is waiting here.";
      case "unsupported":
        return "This field does not accept multi-line insertion or this text: it is waiting here — copy and paste it.";
      case "refused":
        return macos
          ? "macOS refused input into this field (check Accessibility permission in System Settings): your text is waiting here."
          : linux
            ? "The system refused input into this field: your text is waiting here."
            : "Windows refused input into this field (administrator app?): your text is waiting here.";
    }
  }
  switch (reason) {
    case "target-changed":
      return "Le champ a changé juste avant l’écriture : rien n’a été saisi.";
    case "modifiers-held":
      return macos
        ? "Une touche (Contrôle, Maj, Option ou Commande) était encore enfoncée : rien n’a été écrit, le texte vous attend ici."
        : linux
          ? "Une touche (Ctrl, Maj, Alt ou Super) était encore enfoncée : rien n’a été écrit, le texte vous attend ici."
          : "Une touche (Ctrl, Maj, Alt ou Windows) était encore enfoncée : rien n’a été écrit, le texte vous attend ici.";
    case "unsupported":
      return "Ce champ n’accepte pas l’insertion de plusieurs lignes ou de ce texte : le texte vous attend ici, copiez-le puis collez-le.";
    case "refused":
      return macos
        ? "macOS a refusé la saisie dans ce champ (vérifiez l’autorisation Accessibilité dans Réglages Système) : le texte vous attend ici."
        : linux
          ? "Le système a refusé la saisie dans ce champ : le texte vous attend ici."
          : "Windows a refusé la saisie dans ce champ (application administrateur ?) : le texte vous attend ici.";
  }
}

/** Rambler's safety filter refused a passage (a `blocked` draft part). */
export const SAFETY_BLOCK_TITLE = "Rambler a refusé de transcrire ce passage (filtre du service).";
export const SAFETY_BLOCK_DETAIL = "Rien n’a été inséré. Reformulez ou dictez à nouveau.";
export const SAFETY_BLOCK_TEXT = `${SAFETY_BLOCK_TITLE} ${SAFETY_BLOCK_DETAIL}`;

export function safetyBlockCopy(locale: Locale = "fr"): { title: string; detail: string; text: string } {
  if (locale === "en") {
    const title = "Rambler refused to transcribe this passage (service safety filter).";
    const detail = "Nothing was inserted. Rephrase or dictate again.";
    return { title, detail, text: `${title} ${detail}` };
  }
  return { title: SAFETY_BLOCK_TITLE, detail: SAFETY_BLOCK_DETAIL, text: SAFETY_BLOCK_TEXT };
}

export function keptReasonText(reason: KeptReason, locale: Locale = "fr", os: PlatformOs = "windows"): string {
  const en = locale === "en";
  switch (reason.kind) {
    case "sambler-destination":
      return en
        ? "As requested, the text was not inserted. Copy it whenever you like."
        : "Comme demandé, le texte n’a pas été inséré. Copiez-le quand vous voulez.";
    case "target-changed":
      return targetChangeText(reason.change, locale);
    case "not-written":
      return notWrittenText(reason.reason, locale, os);
    case "uncertain-target":
      return en
        ? `${uncertainReasonText(reason.reason, locale)} Your text is waiting here: copy and paste it.`
        : `${uncertainReasonText(reason.reason, locale)} Le texte vous attend ici : copiez-le puis collez-le.`;
    case "incomplete":
      return en
        ? "Some passages are missing or need review: nothing was inserted automatically."
        : "Des passages manquent ou sont à revoir : rien n’a été inséré automatiquement.";
  }
}

export function uncertainReasonText(reason: UncertainReason, locale: Locale = "fr"): string {
  if (locale === "en") {
    switch (reason) {
      case "no-focused-field":
        return "No text field was active.";
      case "read-only":
        return "The field is read-only.";
      case "selection":
        return "Text was selected and would have been replaced.";
      case "elevated":
        return "The app is running with administrator privileges.";
      case "terminal":
        return "A terminal does not receive direct dictation.";
      case "remote-desktop":
        return "A Remote Desktop field cannot be verified.";
      case "unresponsive":
        return "The application was not responding.";
      case "unsupported":
        return "This type of field is not supported yet.";
    }
  }
  switch (reason) {
    case "no-focused-field":
      return "Aucun champ de saisie n’était actif.";
    case "read-only":
      return "Le champ est en lecture seule.";
    case "selection":
      return "Du texte était sélectionné : il aurait été remplacé.";
    case "elevated":
      return "L’application fonctionne avec des droits d’administrateur.";
    case "terminal":
      return "Un terminal ne reçoit pas la dictée directement.";
    case "remote-desktop":
      return "Le champ d’un Bureau à distance ne peut pas être vérifié.";
    case "unresponsive":
      return "L’application ne répondait pas.";
    case "unsupported":
      return "Ce type de champ n’est pas encore pris en charge.";
  }
}

export function interruptReasonText(
  reason: InterruptReason,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    switch (reason.kind) {
      case "microphone-stalled":
        return "The microphone stopped sending audio.";
      case "microphone":
        return micErrorText(reason.error, locale, os);
      case "capture-overflow":
        return "Audio capture fell behind: the recording is incomplete.";
      case "network":
        return "The connection to the service was lost.";
      case "access-refused":
        return "The service refused access.";
      case "throttled":
        return "The service is temporarily limiting requests.";
      case "timeout":
        return "The service did not respond in time.";
      case "service":
        return "The service encountered an error.";
      case "system-interrupted":
        return macos
          ? "Your Mac was locked or went to sleep."
          : linux
            ? "The session was locked or went to sleep."
            : "Windows was locked or went to sleep.";
      case "consent-withdrawn":
        return "You turned off dictation with Rambler.";
      case "duration-limit":
        return "The maximum duration for a single dictation (5 minutes) was reached.";
    }
  }
  switch (reason.kind) {
    case "microphone-stalled":
      return "Le micro n’envoyait plus de son.";
    case "microphone":
      return micErrorText(reason.error, locale, os);
    case "capture-overflow":
      return "La capture audio a pris du retard : l’enregistrement est incomplet.";
    case "network":
      return "La connexion au service a été perdue.";
    case "access-refused":
      return "Le service a refusé l’accès.";
    case "throttled":
      return "Le service limite temporairement les demandes.";
    case "timeout":
      return "Le service n’a pas répondu à temps.";
    case "service":
      return "Le service a rencontré une erreur.";
    case "system-interrupted":
      return macos
        ? "Votre Mac a été verrouillé ou mis en veille."
        : linux
          ? "La session a été verrouillée ou mise en veille."
          : "Windows a été verrouillé ou mis en veille.";
    case "consent-withdrawn":
      return "Vous avez désactivé la dictée avec Rambler.";
    case "duration-limit":
      return "La durée maximale d’une dictée (5 minutes) est atteinte.";
  }
}

function refusalView(reason: RefusalReason, locale: Locale, os: PlatformOs): OutcomeView {
  const en = locale === "en";
  const title = en ? "Dictation did not start" : "La dictée n’a pas démarré";
  switch (reason.kind) {
    case "needs-consent":
      return {
        tone: "info",
        title,
        detail: en ? "Enable dictation with Rambler first." : "Activez d’abord la dictée avec Rambler.",
        actions: ["enable-dictation"],
      };
    case "needs-access":
      return {
        tone: "info",
        title,
        detail: en ? "Configure Rambler access first." : "Configurez d’abord l’accès à Rambler.",
        actions: ["configure-access"],
      };
    case "unavailable":
      return {
        tone: "error",
        title: en ? "Dictation unavailable" : "Dictée indisponible",
        detail: unavailableReasonText(reason.reason, locale, os),
        actions: ["retry"],
      };
    case "protected-field":
      return {
        tone: "warning",
        title: en ? "Protected field" : "Champ protégé",
        detail: en
          ? "Sambler never sends audio in a password field or on a secure screen."
          : "Sambler n’envoie aucun son dans un champ de mot de passe ni sur un écran sécurisé.",
        actions: [],
      };
    case "session-locked":
      return {
        tone: "warning",
        title: en ? "Session locked" : "Session verrouillée",
        detail: en
          ? "Sambler does not start dictation while the session is locked."
          : "Sambler ne démarre pas de dictée pendant que la session est verrouillée.",
        actions: [],
      };
    case "busy":
      return {
        tone: "warning",
        title: en ? "The last sentence was not recorded" : "La dernière phrase n’a pas été enregistrée",
        detail: en
          ? "Sambler was still writing the previous dictation. Say it again."
          : "Sambler écrivait encore la dictée précédente. Redites-la.",
        actions: [],
      };
    case "uncertain-target":
      return {
        tone: "warning",
        title: en
          ? "Sambler cannot safely type in this field"
          : "Sambler ne peut pas écrire sûrement dans ce champ",
        detail: en
          ? `${uncertainReasonText(reason.reason, locale)} You can dictate inside Sambler, then copy the text.`
          : `${uncertainReasonText(reason.reason, locale)} Vous pouvez dicter dans Sambler, puis copier le texte.`,
        actions: ["dictate-in-sambler"],
      };
    case "pending-draft":
      return {
        tone: "warning",
        title: en
          ? "Text is waiting in Sambler: copy it or press the shortcut again to replace it"
          : "Un texte attend dans Sambler : copiez-le ou rappuyez sur le raccourci pour le remplacer",
        actions: ["open-recents"],
      };
    case "microphone":
      return {
        tone: "error",
        title: en ? "Could not open the microphone" : "Le micro n’a pas pu s’ouvrir",
        detail: micErrorText(reason.error, locale, os),
        actions: reason.error.kind === "access-denied" ? ["open-mic-privacy"] : [],
      };
  }
}

/**
 * `blocked`: the draft of this outcome has a part refused by Rambler's safety
 * filter (known only from the draft's part statuses, never from its text).
 */
export function describeOutcome(
  outcome: TakeOutcome,
  hasDraft: boolean,
  blocked = false,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): OutcomeView {
  const en = locale === "en";
  const draftAction: OutcomeAction[] = hasDraft ? ["open-recents"] : [];
  switch (outcome.kind) {
    case "inserted":
      return {
        tone: "success",
        title: en ? "Text sent to the field" : "Texte transmis au champ",
        actions: [],
      };
    case "copied-to-clipboard":
    case "waiting-for-field": {
      const pasteKey = os === "macos" ? "⌘V" : "Ctrl+V";
      const waiting = outcome.kind === "waiting-for-field";
      if (waiting && !outcome.copied) {
        return {
          tone: "info",
          title: en ? "Go back to the field" : "Revenez dans le champ",
          detail: en ? "The text will be pasted there." : "Le texte s’y collera.",
          actions: draftAction,
        };
      }
      return {
        tone: "success",
        title: en ? `Copied to clipboard — press ${pasteKey} to paste` : `Texte copié — faites ${pasteKey} pour le coller`,
        detail: waiting
          ? en
            ? "If you go back to the field within two minutes, it is pasted there for you."
            : "Si vous revenez dans le champ d’ici deux minutes, il s’y colle tout seul."
          : undefined,
        actions: draftAction,
      };
    }
    case "inserted-partially":
      return {
        tone: "warning",
        title: en
          ? "Check the field — only part of the text may have been typed"
          : "Vérifiez le champ, une partie du texte a pu être saisie",
        detail: hasDraft
          ? en
            ? "The full text is still available in Recents."
            : "Le texte complet reste disponible dans Récents."
          : undefined,
        actions: draftAction,
      };
    case "kept-in-sambler":
      return {
        tone: "info",
        title: en ? "Text kept in Sambler" : "Texte dans Sambler",
        detail: keptReasonText(outcome.reason, locale, os),
        actions: draftAction,
      };
    case "no-text":
      if (blocked) {
        const block = safetyBlockCopy(locale);
        return { tone: "warning", title: block.title, detail: block.detail, actions: draftAction };
      }
      return {
        tone: "info",
        title: en ? "No text recognized" : "Aucun texte obtenu",
        detail: en
          ? "Rambler did not recognize any speech. Check your microphone and try again."
          : "Rambler n’a reconnu aucune parole. Vérifiez le micro puis réessayez.",
        actions: [],
      };
    case "cancelled":
      return {
        tone: "info",
        title: en ? "Dictation cancelled" : "Dictée annulée",
        detail: en ? "Nothing was inserted." : "Rien n’a été inséré.",
        actions: [],
      };
    case "interrupted": {
      const limit = outcome.reason.kind === "duration-limit";
      const recovery = outcome.recovered
        ? en
          ? "Passages already received are in Recents."
          : "Les passages déjà reçus sont dans Récents."
        : en
          ? "No text recovered."
          : "Aucun texte récupéré.";
      const actions: OutcomeAction[] = outcome.recovered ? draftAction : [];
      if (outcome.reason.kind === "microphone" && outcome.reason.error.kind === "access-denied") {
        actions.push("open-mic-privacy");
      }
      return {
        tone: limit ? "info" : "error",
        title: limit
          ? en
            ? "Dictation finished at the maximum duration"
            : "Dictée terminée à la durée maximale"
          : en
            ? "Dictation interrupted"
            : "Dictée interrompue",
        detail: `${interruptReasonText(outcome.reason, locale, os)} ${recovery}`,
        actions,
      };
    }
    case "refused":
      return refusalView(outcome.reason, locale, os);
  }
}

// ------------------------------------------------------------------ errors

export const GENERIC_ERROR = "L’opération n’a pas abouti. Réessayez.";

export function genericError(locale: Locale = "fr"): string {
  return locale === "en" ? "The operation did not succeed. Please try again." : GENERIC_ERROR;
}

/** Command errors: `message` is localized and text-free by contract. */
export function commandErrorText(error: CommandError, fallback?: string, locale: Locale = "fr"): string {
  return error.message.trim() || fallback || genericError(locale);
}

/** `copy_draft` / `copy_history_entry` codes (shell/commands.rs). */
const CLIPBOARD_CODES: Record<string, ClipboardError | "no-draft"> = {
  "clipboard-busy": "busy",
  "clipboard-exclusion-failed": "exclusion-failed",
  "clipboard-other": "other",
  "no-draft": "no-draft",
};

export function clipboardErrorText(
  error: CommandError,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const nonWindows = os === "linux" || os === "macos";
  if (locale === "en") {
    switch (CLIPBOARD_CODES[error.code]) {
      case "busy":
        return "The clipboard is busy with another app. Try again in a moment.";
      case "exclusion-failed":
        return nonWindows
          ? "Copy cancelled: could not exclude this text from clipboard history. Your text stays in Sambler."
          : "Copy cancelled: Windows could not exclude this text from clipboard history (Win+V). Your text stays in Sambler.";
      case "no-draft":
        return "There is no longer any text to copy.";
      case "other":
        return "Copy failed. Your text stays in Sambler.";
      default:
        return commandErrorText(error, "Copy failed. Your text stays in Sambler.", locale);
    }
  }
  switch (CLIPBOARD_CODES[error.code]) {
    case "busy":
      return "Le presse-papiers est occupé par une autre application. Réessayez dans un instant.";
    case "exclusion-failed":
      return nonWindows
        ? "Copie annulée : impossible d’exclure ce texte de l’historique du presse-papiers. Le texte reste dans Sambler."
        : "Copie annulée : Windows n’a pas pu exclure ce texte de l’historique du presse-papiers (Win+V). Le texte reste dans Sambler.";
    case "no-draft":
      return "Il n’y a plus de texte à copier.";
    case "other":
      return "La copie a échoué. Le texte reste dans Sambler.";
    default:
      return commandErrorText(error, "La copie a échoué. Le texte reste dans Sambler.", locale);
  }
}

/** Does this command error mean Windows blocks the microphone? (`mic-<kind>` codes) */
export function isMicAccessDenied(error: CommandError): boolean {
  return error.code === "mic-access-denied";
}

// ------------------------------------------------------------------ shortcut

export function shortcutRejectionText(
  reason: ShortcutRejection,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    switch (reason) {
      case "modifier-only":
        return "Add a main key: a letter, digit, Space, or function key.";
      case "windows-key":
        return macos
          ? "With the Command key (⌘), only ⌃+⌘ or Right ⌘ is allowed (other combos are reserved by macOS)."
          : linux
            ? "With the Super key, only Ctrl+Super is allowed."
            : "With the Windows key, only Ctrl+Win is allowed (other combos are reserved by Windows).";
      case "f12":
        return linux || macos
          ? "F12 is reserved by the system: choose another key."
          : "F12 is reserved by Windows: choose another key.";
      case "ctrl-alt":
        return macos
          ? "⌃+⌥ is reserved for VoiceOver and some keyboards: choose another shortcut."
          : "Ctrl+Alt is used for AltGr characters on some keyboards: choose another shortcut.";
      case "macos-option-letter":
        return "With Option on macOS, letter keys produce special characters. Use ⌃+⌘, Right ⌥, ⌥+Space, or ⌃+⇧+<letter>.";
      case "needs-modifier":
        return macos
          ? "Add Control, Option, or Shift so this key keeps working in your apps."
          : "Add Ctrl, Alt, or Shift so this key keeps working in your apps.";
      case "needs-two-modifiers":
        return macos
          ? "With a letter, use ⌃+⇧ (for a digit or Shift+Space, ⌃+⇧ or ⌥+⇧; or use ⌃+⌘ or ⌥+Space)."
          : linux
            ? "With a letter, digit, or Shift+Space, combine two modifiers: Ctrl+Shift or Alt+Shift (or use Ctrl+Super or Alt+Space)."
            : "With a letter, digit, or Shift+Space, combine two modifiers: Ctrl+Shift or Alt+Shift (or use Ctrl+Win or Alt+Space).";
      case "reserved":
        return macos
          ? "Option+F4 is reserved by the system: choose another shortcut."
          : "Alt+F4 closes windows: choose another shortcut.";
      case "unsupported-key":
        return "This key cannot be used as a shortcut. Choose a letter, digit, Space, or function key.";
    }
  }
  switch (reason) {
    case "modifier-only":
      return "Ajoutez une touche principale : une lettre, un chiffre, Espace ou une touche de fonction.";
    case "windows-key":
      return macos
        ? "Avec la touche Commande (⌘), seules ⌃+⌘ ou ⌘ droit sont autorisées (les autres sont réservées à macOS)."
        : linux
          ? "Avec la touche Super, seule la combinaison Ctrl+Super est autorisée."
          : "Avec la touche Windows, seule la combinaison Ctrl+Win est autorisée (les autres sont réservées à Windows).";
    case "f12":
      return linux || macos
        ? "F12 est réservée par le système : choisissez une autre touche."
        : "F12 est réservée par Windows : choisissez une autre touche.";
    case "ctrl-alt":
      return macos
        ? "⌃+⌥ est réservé à VoiceOver et à certains claviers : choisissez une autre combinaison."
        : "Ctrl+Alt sert à écrire des caractères (AltGr) : choisissez une autre combinaison.";
    case "macos-option-letter":
      return "Avec Option sur macOS, les lettres produisent des caractères spéciaux. Utilisez ⌃+⌘, ⌥ droit, ⌥+Espace ou ⌃+⇧+<lettre>.";
    case "needs-modifier":
      return macos
        ? "Ajoutez Contrôle, Option ou Maj pour ne pas bloquer cette touche dans vos applications."
        : "Ajoutez Ctrl, Alt ou Maj pour ne pas bloquer cette touche dans vos applications.";
    case "needs-two-modifiers":
      return macos
        ? "Avec une lettre, utilisez ⌃+⇧ (avec un chiffre ou ⇧+Espace, ⌃+⇧ ou ⌥+⇧\u00a0; ou utilisez ⌃+⌘ ou ⌥+Espace)."
        : linux
          ? "Avec une lettre, un chiffre ou Maj+Espace, combinez deux touches\u00a0: Ctrl+Maj ou Alt+Maj (ou utilisez Ctrl+Super ou Alt+Espace)."
          : "Avec une lettre, un chiffre ou Maj+Espace, combinez deux touches\u00a0: Ctrl+Maj ou Alt+Maj (ou utilisez Ctrl+Win ou Alt+Espace).";
    case "reserved":
      return macos
        ? "Option+F4 est réservée par le système : choisissez une autre combinaison."
        : "Alt+F4 ferme les fenêtres : choisissez une autre combinaison.";
    case "unsupported-key":
      return "Cette touche ne peut pas servir de raccourci. Choisissez une lettre, un chiffre, Espace ou une touche de fonction.";
  }
}

/** A refused shortcut keeps the previous one (save_settings code `shortcut`). */
export function shortcutSaveErrorText(
  error: CommandError,
  current: string,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (error.code === "save-failed") return commandErrorText(error, undefined, locale);
  if (locale === "en") {
    const detail =
      error.code === "shortcut"
        ? macos
          ? "This shortcut may already be in use by macOS or another app."
          : linux
            ? "This shortcut may already be in use by the system or another app."
            : "This shortcut may already be in use by Windows or another app."
        : commandErrorText(error, "", locale);
    return `Could not register the shortcut. ${detail} The previous shortcut stays active: ${formatShortcut(current, locale, os)}.`
      .replace(/\s+\./g, ".")
      .replace(/ {2,}/g, " ");
  }
  const detail =
    error.code === "shortcut"
      ? macos
        ? "Cette combinaison est peut-être déjà utilisée par macOS ou par une autre application."
        : linux
          ? "Cette combinaison est peut-être déjà utilisée par le système ou par une autre application."
          : "Cette combinaison est peut-être déjà utilisée par Windows ou par une autre application."
      : commandErrorText(error, "", locale);
  return `Le raccourci n’a pas pu être enregistré. ${detail} L’ancien raccourci reste actif : ${formatShortcut(current, locale, os)}.`
    .replace(/\s+\./g, ".")
    .replace(/ {2,}/g, " ");
}

/**
 * A refused setting is rolled back; `save-failed` means it applies for this
 * session but could not be written to disk, so it is kept.
 */
export function settingSaveErrorText(error: CommandError, locale: Locale = "fr"): string {
  if (error.code === "save-failed") return commandErrorText(error, undefined, locale);
  if (locale === "en") {
    return `This setting could not be saved. ${commandErrorText(error, "", locale)}`.trim();
  }
  return `Ce réglage n’a pas pu être enregistré. ${commandErrorText(error, "", locale)}`.trim();
}

// ------------------------------------------------------------------ access

export function accessSourceText(
  source: AccessSource,
  locale: Locale = "fr",
  os: PlatformOs = "windows",
): string {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    switch (source) {
      case "none":
        return "No access configured";
      case "environment":
        return linux || macos ? "RAMBLER_* environment variables" : "Windows RAMBLER_* environment variables";
      case "builtin":
        return "Built into Sambler";
      case "saved":
        return macos
          ? "Remembered on this Mac, encrypted in macOS Keychain"
          : linux
            ? "Remembered on this PC, encrypted in your system keyring"
            : "Remembered on this PC, encrypted for your Windows account";
      case "session":
        return "For this session only (forgotten on exit)";
    }
  }
  switch (source) {
    case "none":
      return "Aucun accès configuré";
    case "environment":
      return linux || macos
        ? "Variables d’environnement RAMBLER_*"
        : "Variables d’environnement RAMBLER_* de Windows";
    case "builtin":
      return "Intégré à Sambler";
    case "saved":
      return macos
        ? "Mémorisé sur ce Mac, chiffré dans le trousseau macOS"
        : linux
          ? "Mémorisé sur ce PC, chiffré dans votre trousseau système"
          : "Mémorisé sur ce PC, chiffré pour votre compte Windows";
    case "session":
      return "Pour cette session seulement (oublié à la fermeture)";
  }
}

// ------------------------------------------------------------------ insertion

export const INSERTION_LABELS = {
  paste: "Instantanée (collage, presse-papiers restauré)",
  typing: "Frappe caractère par caractère",
} as const;

export const INSERTION_DESCRIPTIONS = {
  paste:
    "Le texte est collé d’un seul coup, puis votre presse-papiers précédent est remis en place. Le texte collé n’entre pas dans l’historique du presse-papiers (Win+V).",
  typing:
    "Plus lent : le texte est tapé comme au clavier, sans jamais toucher au presse-papiers. Une seule ligne à la fois.",
} as const;

export const INSERTION_TARGET_LABELS = {
  "original-field": "Dans le champ de départ",
  "cursor-at-end": "Là où se trouve le curseur à la fin",
} as const;

export const INSERTION_TARGET_DESCRIPTIONS = {
  "original-field":
    "Même si vous changez de fenêtre pendant la dictée, du moment que vous y revenez ; sinon le texte reste dans Sambler.",
  "cursor-at-end": "Le texte va dans le champ où se trouve le curseur quand vous terminez la dictée.",
} as const;

export const PASSWORD_NEVER_TEXT = "Un champ de mot de passe ne reçoit jamais de texte.";

export function insertionCopy(locale: Locale = "fr", os: PlatformOs = "windows") {
  const linux = os === "linux";
  const macos = os === "macos";
  if (locale === "en") {
    return {
      labels: {
        paste: "Instant (paste, clipboard restored)",
        typing: "Character-by-character typing",
      },
      descriptions: {
        paste: macos
          ? "Text is pasted in one shot (⌘V), then your previous clipboard is restored. Pasted text stays out of clipboard history."
          : linux
            ? "Text is pasted in one shot, then your previous clipboard is restored. Pasted text stays out of clipboard history."
            : "Text is pasted in one shot, then your previous clipboard is restored. Pasted text stays out of clipboard history (Win+V).",
        typing: macos
          ? "Slower: single-line text is typed like a keyboard without touching the clipboard. Multi-line text automatically uses paste (⌘V, clipboard restored)."
          : "Slower: text is typed like a keyboard without ever touching the clipboard. Single line only.",
      },
      targetLabels: {
        "original-field": "In the starting field",
        "cursor-at-end": "Wherever the cursor is at the end",
      },
      targetDescriptions: {
        "original-field":
          "Even if you switch windows while speaking, as long as you return to it; otherwise the text stays in Sambler.",
        "cursor-at-end": "Text goes into whichever field has the cursor when you finish speaking.",
      },
      passwordNever: "A password field never receives text.",
    } as const;
  }
  return {
    labels: INSERTION_LABELS,
    descriptions: macos
      ? {
          paste:
            "Le texte est collé d’un seul coup (⌘V), puis votre presse-papiers précédent est remis en place. Le texte collé reste à l’écart de l’historique du presse-papiers.",
          typing:
            "Plus lent : un texte sur une seule ligne est tapé comme au clavier, sans toucher au presse-papiers. Un texte de plusieurs lignes utilise automatiquement le collage (⌘V, presse-papiers restauré).",
        }
      : linux
        ? {
            paste:
              "Le texte est collé d’un seul coup, puis votre presse-papiers précédent est remis en place. Le texte collé reste à l’écart de l’historique du presse-papiers.",
            typing: INSERTION_DESCRIPTIONS.typing,
          }
        : INSERTION_DESCRIPTIONS,
    targetLabels: INSERTION_TARGET_LABELS,
    targetDescriptions: INSERTION_TARGET_DESCRIPTIONS,
    passwordNever: PASSWORD_NEVER_TEXT,
  } as const;
}

// ------------------------------------------------------------------ stats

const countsByLocale: Record<Locale, Intl.NumberFormat> = {
  fr: new Intl.NumberFormat("fr-FR"),
  en: new Intl.NumberFormat("en-US"),
};

/** Localized thousands separator: "1 234" (fr) or "1,234" (en). */
export function formatCount(value: number, locale: Locale = "fr"): string {
  return countsByLocale[locale].format(Math.max(0, Math.round(value)));
}

/** French singular for 0 & 1 ("0 mot", "1 mot", "2 mots"); English singular for 1 ("0 words", "1 word", "2 words"). */
export function wordsUnit(value: number, locale: Locale = "fr"): string {
  if (locale === "en") return value === 1 ? "word" : "words";
  return value < 2 ? "mot" : "mots";
}

export function takesText(value: number, locale: Locale = "fr"): string {
  if (locale === "en") {
    return value === 1 ? `${formatCount(value, locale)} dictation` : `${formatCount(value, locale)} dictations`;
  }
  return value < 2 ? `${formatCount(value, locale)} dictée` : `${formatCount(value, locale)} dictées`;
}
