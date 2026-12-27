// Localized UI copy for Sambler's primary screens (French & English).
// Keep every French string intact so existing tests and French UX stay exact.

import type { DeepStringRecord } from "./index";

export const SCREENS_FR = {
  common: {
    loading: "Chargement…",
    retry: "Réessayer",
    cancel: "Annuler",
    save: "Enregistrer",
    clear: "Effacer",
    close: "Fermer",
  },
  home: {
    srTitle: "Accueil, ",
    lastDictationHeading: "Dernière dictée",
  },
  firstRun: {
    steps: {
      consent: "Activation",
      appearance: "Apparence",
      microphone: "Micro",
      access: "Accès à Rambler",
      try: "Essai",
    },
    stepsAriaLabel: "Étapes de la prise en main",
    stepDoneSr: " (terminée)",
    stepCounter: "Étape {current} sur {total}",
    close: "Fermer la prise en main",
    back: "Retour",
    continue: "Continuer",
    later: "Plus tard",
    finish: "Terminer la prise en main",
    languageSwitcherLabel: "Langue de l’interface",
    consent: {
      title: "Votre voix est transmise à Google pendant que vous parlez",
      lead: "Sambler transcrit uniquement avec Rambler, le service de reconnaissance vocale de Google. Rien n’est envoyé tant que vous n’avez pas activé la dictée.",
      sentTitle: "Ce que reçoit Google",
      sentItem1: "Le son de votre voix pendant une dictée, et les fichiers audio que vous choisissez de transcrire.",
      sentItem2:
        "La langue choisie, vos mots du dictionnaire ou consignes Rambler (si configurés) et des paramètres techniques.",
      sentItem3: "Les données d’accès à Rambler de la session.",
      sentItem4: "L’adresse réseau de votre connexion.",
      keptTitle: "Ce qui reste sur ce PC",
      keptTitleMacos: "Ce qui reste sur ce Mac",
      keptItem1: "Le nom de l’application et le titre de la fenêtre où vous écrivez.",
      keptItem2: "Le texte de vos documents, votre sélection et votre presse-papiers.",
      keptItem3: "Le test du micro\u00A0: il mesure le niveau ici, sans rien envoyer.",
      keptItem4: "Aucun enregistrement audio n’est conservé.",
      cancelStrong: "Annuler",
      cancelNote:
        " une dictée, ou désactiver la transmission dans les réglages, coupe aussitôt la capture et l’envoi. Ce qui a déjà été transmis reste du côté du service. Les conditions de conservation et d’usage sont celles du fournisseur de votre accès à Rambler.",
      alreadyEnabled:
        "La dictée avec Rambler est activée sur ce PC (désactivable dans Réglages, Confidentialité).",
      alreadyEnabledMacos:
        "La dictée avec Rambler est activée sur ce Mac (désactivable dans Réglages, Confidentialité).",
      enableButton: "Activer la dictée avec Rambler",
      enabledAnnouncement: "Dictée avec Rambler activée.",
    },
    appearance: {
      title: "Choisissez votre style",
      lead: "Tout change sous vos yeux. Vous pourrez y revenir dans Réglages, Apparence.",
    },
    microphone: {
      title: "Choisissez votre micro",
      lead: "Essayez le niveau\u00A0: parlez quelques secondes et regardez les barres. Ce test ne transmet rien.",
    },
    access: {
      title: "Accès à Rambler",
      loadFailed: "L’état de l’accès n’a pas pu être lu.",
      configuredLead: "Un accès au service est configuré sur ce PC.",
      configuredLeadMacos: "Un accès au service est configuré sur ce Mac.",
      setupLead:
        "Sambler a besoin de vos données d’accès au service. Elles sont transmises une fois à la partie native de l’application, puis ne sont plus jamais affichées.",
      submitLabel: "Enregistrer et continuer",
      asideNoAccess:
        "Sans accès, la dictée restera indisponible. Vous pourrez le configurer dans Réglages.",
    },
    try: {
      title: "Essayez une phrase",
      // No-break space in "14 h": the hour never splits across lines.
      sentence: "Rendez-vous jeudi à 14\u00A0h",
      holdBefore: "Maintenez ",
      holdMiddle: ", dites ",
      holdAfter: ", puis relâchez.",
      smartBefore: "Maintenez ou appuyez brièvement sur ",
      smartMiddle: ", dites ",
      smartAfter: ", puis relâchez ou rappuyez.",
      toggleBefore: "Appuyez sur ",
      toggleMiddle: ", dites ",
      toggleAfter: ", puis appuyez de nouveau.",
      quoteOpen: "«\u00A0",
      quoteClose: "\u00A0»",
      dictateInSambler: "Dicter dans Sambler, sans raccourci",
      outcomeHeading: "Résultat de l’essai",
      obtainedTitle: "Texte obtenu",
      shortcutCardTitle: "Raccourci et geste",
      shortcutCardHint:
        "Modifiez votre raccourci dès maintenant si vous préférez une autre combinaison ou une touche dédiée.",
      shortcutLabel: "Raccourci",
      gestureLegend: "Geste",
      gestureHold: "Maintenir",
      gestureToggle: "Bascule",
      gestureSmart: "Intelligent",
      cancelHintBefore: "Pour annuler pendant l’essai, appuyez sur ",
      cancelHintAfter: " ou choisissez «\u00A0Annuler\u00A0».",
    },
  },
  settings: {
    title: "Réglages",
    lead: "Chaque modification est enregistrée aussitôt et s’applique à la prochaine dictée. Désactiver la dictée avec Rambler prend effet immédiatement.",
    loading: "Chargement des réglages…",
    loadFailed: "Les réglages n’ont pas pu être chargés.",
    tocAriaLabel: "Sections des réglages",
    sections: {
      appearance: "Apparence",
      microphone: "Micro",
      shortcut: "Raccourci",
      language: "Langue",
      insertion: "Insertion",
      destination: "Destination",
      indicator: "Barre de dictée",
      recents: "Récents",
      startup: "Démarrage",
      access: "Accès à Rambler",
      privacy: "Confidentialité",
    },
    microphone: {
      title: "Micro",
      accessDenied: "Windows bloque l’accès au micro pour les applications de bureau.",
      accessDeniedLinux: "Le système bloque l’accès au micro.",
      accessDeniedMacos:
        "macOS bloque l’accès au micro. Autorisez Sambler dans Réglages Système → Confidentialité et sécurité → Micro.",
      audioModeLegend: "Traitement audio Windows",
      audioSpeechLabel: "Voix Windows (recommandé)",
      audioSpeechDesc:
        "Active la capture vocale Windows (beamforming, niveau automatique et réduction de bruit) sur les micros d’ordinateur portable.",
      audioRawLabel: "Signal brut (micro USB / XLR)",
      audioRawDesc:
        "Contourne les traitements Windows pour les micros externes de studio déjà réglés.",
      warmModeLegend: "Réactivité du micro",
      warmAfterUseLabel: "Prêt 20\u00A0s après dictée (recommandé)",
      warmAfterUseDesc:
        "Garde le micro ouvert 20\u00A0s après une dictée pour enchaîner sans coupure du début. Le reste du temps, il n’écoute pas\u00A0: il est seulement prêt à démarrer vite (en Bluetooth, il est fermé).",
      warmAfterUseDescLinux:
        "Garde le micro ouvert 20\u00A0s après une dictée pour enchaîner sans coupure du début, puis le ferme (en Bluetooth, il est fermé aussitôt).",
      warmPreRollLabel: "Pré-tampon instantané (300\u00A0ms en mémoire)",
      warmPreRollDesc:
        "Capture le tout début du premier mot sur micro filaire (icône micro Windows active, suspendu automatiquement en Bluetooth, effacé au verrouillage).",
      warmPreRollLabelLinux: "Pré-tampon instantané (220\u00A0ms en mémoire)",
      warmPreRollDescLinux:
        "Capture le tout début du premier mot dans un tampon de 220\u00A0ms en mémoire vive (effacé à l’arrêt et au verrouillage de session).",
      warmPreRollLabelMacos: "Pré-tampon instantané (220\u00A0ms en mémoire)",
      warmPreRollDescMacos:
        "Capture le tout début du premier mot dans un tampon de 220\u00A0ms en mémoire vive (voyant micro macOS actif, effacé à l’arrêt et au verrouillage).",
      warmOnDemandLabel: "À la demande",
      warmOnDemandDesc:
        "Le micro ne s’ouvre qu’au moment de dicter (peut ajouter un court délai à l’ouverture).",
    },
    shortcut: {
      title: "Raccourci et geste",
      gestureLegend: "Geste",
      holdLabel: "Maintenir pour parler",
      holdDesc: "Gardez le raccourci enfoncé pendant que vous parlez, relâchez pour terminer.",
      toggleLabel: "Bascule (appuyer pour démarrer, rappuyer pour arrêter)",
      toggleDesc: "Appuyez une fois pour commencer, une seconde fois pour terminer.",
      smartLabel: "Intelligent (maintenir ou appui court)",
      smartDesc:
        "Un appui court laisse le micro ouvert\u00A0; un appui maintenu s’arrête au relâchement.",
      cancelWithEscapeLabel: "Annuler avec Échap pendant la dictée",
      cancelWithEscapeDesc:
        "Échap n’est intercepté que pendant une dictée\u00A0; rien n’est inséré.",
    },
    language: {
      title: "Langue",
      desc: "La langue que Sambler reconnaît, figée au début de chaque dictée. Toutes les langues prises en charge par Rambler sont disponibles.",
      uiLanguageLabel: "Langue de l’interface",
      uiLanguageDesc: "S’applique immédiatement aux fenêtres et à la barre de dictée, sans redémarrer.",
      uiLanguageSystem: "Suivre Windows",
      uiLanguageSystemLinux: "Suivre le système",
      uiLanguageSystemMacos: "Suivre macOS",
      uiLanguageFr: "Français",
      uiLanguageEn: "English",
      quickGroupAria: "Langues fréquentes",
      quickLabel: "Accès rapide\u00A0:",
      dictationLabel: "Langue de dictée",
    },
    insertion: {
      title: "Insertion",
      desc: "Comment le texte arrive dans les navigateurs, Outlook et les applications web. Le Bloc-notes, WordPad et Word le reçoivent toujours directement.",
      descLinux: "Comment le texte est inséré dans les applications.",
      waylandNote:
        "Sous Wayland, Sambler utilise le collage (ou la copie automatique)\u00A0: la frappe caractère par caractère n’est pas disponible.",
      legend: "Méthode d’insertion",
    },
    destination: {
      title: "Destination",
      legend: "Où insérer le texte",
      disabledPrefix: "Sans effet tant que le texte est toujours gardé dans Sambler. ",
      alwaysKeepLabel: "Toujours garder le texte dans Sambler",
      alwaysKeepDesc:
        "Le texte n’est jamais inséré dans le champ\u00A0: il vous attend dans Récents, prêt à être copié.",
    },
    indicator: {
      title: "Barre de dictée",
      desc: "La petite barre flottante qui montre l’écoute.",
      soundLabel: "Son de début et de fin",
      soundDesc: "Un son discret signale le début de l’écoute et la fin de la dictée.",
      positionLabel: "Position de la barre",
      positionBottomCenter: "En bas de l’écran, au centre",
      positionTopCenter: "En haut de l’écran, au centre",
      positionNearCursor: "Près du curseur",
    },
    recents: {
      title: "Récents",
      desc: "Aucun audio n’est enregistré. Les textes récents restent en mémoire seulement\u00A0; verrouiller Windows ou quitter Sambler les efface.",
      descLinux:
        "Aucun audio n’est enregistré. Les textes récents restent en mémoire seulement\u00A0; verrouiller la session ou quitter Sambler les efface.",
      descMacos:
        "Aucun audio n’est enregistré. Les textes récents restent en mémoire seulement\u00A0; verrouiller votre Mac ou quitter Sambler les efface.",
      durationLegend: "Garder les textes récents pendant",
      hasItems: "Des textes récents sont en mémoire.",
      empty: "Aucun texte récent en mémoire.",
      clearDesc: "Les effacer tout de suite, sans attendre le délai.",
      clearButton: "Effacer maintenant",
      clearedAnnouncement: "Textes récents effacés.",
    },
    startup: {
      title: "Démarrage",
      label: "Démarrer avec Windows",
      labelLinux: "Démarrer avec la session",
      labelMacos: "Ouvrir à l’ouverture de session",
      desc: "Sambler s’ouvre à l’ouverture de session, discrètement dans la zone de notification. Désactivé par défaut.",
      descMacos:
        "Sambler s’ouvre à l’ouverture de session, discrètement dans la barre des menus. Désactivé par défaut.",
      enabledAnnouncement: "Démarrage avec Windows activé.",
      disabledAnnouncement: "Démarrage avec Windows désactivé.",
      enabledAnnouncementLinux: "Démarrage à la connexion activé.",
      disabledAnnouncementLinux: "Démarrage à la connexion désactivé.",
      portableError:
        "L’édition portable ne s’inscrit jamais au démarrage de ce PC\u00A0: lancez Sambler depuis son dossier quand vous en avez besoin.",
      portableErrorMacos:
        "L’édition portable ne s’inscrit jamais au démarrage de ce Mac\u00A0: lancez Sambler depuis son dossier quand vous en avez besoin.",
      fallbackError: "Le démarrage avec Windows n’a pas pu être modifié.",
      fallbackErrorLinux: "Le démarrage à la connexion n’a pas pu être modifié.",
    },
    access: {
      title: "Accès à Rambler",
      desc: "Les données d’accès ne sont jamais réaffichées. Seule l’adresse du service est visible.",
      loadFailed: "L’état de l’accès n’a pas pu être lu.",
      envHint:
        "Ces valeurs viennent des variables d’environnement de Windows. Saisir un autre accès le remplace pour Sambler.",
      envHintLinux:
        "Ces valeurs viennent des variables d’environnement RAMBLER_*. Saisir un autre accès le remplace pour Sambler.",
      builtinHint:
        "Sambler utilise son accès intégré : vous n’avez rien à saisir. Remplacez-le ici seulement si on vous le demande.",
      submitReplace: "Remplacer l’accès",
      submitSave: "Enregistrer l’accès",
      editButton: "Modifier l’accès",
      configureButton: "Configurer l’accès",
      clearButton: "Retirer l’accès",
      clearedAnnouncement: "Accès à Rambler retiré.",
    },
    privacy: {
      title: "Confidentialité",
      consentLabel: "Dictée avec Rambler (Google)",
      consentDesc:
        "Votre voix est transmise à Google pendant que vous parlez, ainsi que les fichiers audio que vous choisissez de transcrire. Désactiver arrête immédiatement toute dictée ou transcription en cours.",
      enabledAnnouncement: "Dictée avec Rambler activée.",
      disabledAnnouncement: "Dictée avec Rambler désactivée. Plus rien n’est envoyé.",
      sentTitle: "Ce que reçoit Google",
      sentBody:
        "Votre voix pendant la dictée, la langue, les données d’accès de la session, ainsi que les mots de votre dictionnaire et vos consignes Rambler si vous en configurez. Sont également transmis les fichiers audio que vous choisissez de transcrire.",
      keptTitle: "Ce qui reste sur ce PC",
      keptTitleMacos: "Ce qui reste sur ce Mac",
      keptBody:
        "Le texte de vos documents, le titre des fenêtres, le presse-papiers, vos expressions et l’historique.",
      historyLabel: "Historique des dictées",
      historyEnabledDesc: "Activé\u00A0: le texte est gardé sur ce PC, chiffré.",
      historyEnabledDescMacos: "Activé\u00A0: le texte est gardé sur ce Mac, chiffré.",
      historyDisabledDesc: "Désactivé.",
      manageHistoryButton: "Gérer l’historique",
      tourLabel: "Présentation",
      tourDesc: "Ce que reçoit Google, le micro, l’accès et un essai guidé.",
      reviewTourButton: "Revoir la prise en main",
    },
  },
  style: {
    title: "Style",
    loadFailed: "Les réglages n’ont pas pu être chargés.",
    lead: "Choisissez comment vos mots deviennent du texte. Sambler ne change jamais vos mots\u00A0: il retouche au plus la ponctuation, les espaces et les majuscules. S’applique à la prochaine dictée.",
    profileCardTitle: "Votre style",
    profileLegend: "Style",
    naturalRulesTitle: "Règles du style Naturel",
    naturalRulesIgnored: "Ces règles sont ignorées en Fidèle.",
    naturalRulesDesc: "Trois retouches légères, chacune réversible.",
    previewTitle: "Aperçu",
    previewDesc: "Sans ouvrir le micro, avec vos réglages actuels, vos mots et vos expressions.",
    sampleLabel: "Phrase telle que Rambler l’écrirait",
    sampleReset: "Revenir à la phrase d’exemple",
    instructions: {
      title: "Consignes pour Rambler (optionnel)",
      faithfulNote:
        "Ignorées en style Fidèle\u00A0: la transcription de Rambler est utilisée sans consignes supplémentaires.",
      presetsAria: "Exemples de consignes Rambler",
      fieldLabel: "Consigne envoyée à Rambler",
      placeholder:
        "Ex.\u00A0: Lorsque j’énumère plusieurs points, formate-les en liste à puces propre.",
      savedAnnouncement: "Consignes Rambler enregistrées.",
      clearedAnnouncement: "Consignes Rambler effacées.",
    },
    commands: {
      title: "Commandes de dictée",
      switchLabel: "Utiliser les commandes de dictée",
      youSay: "Vous dites",
      samblerWrites: "Sambler écrit",
      quoteOpen: "«\u00A0",
      quoteClose: "\u00A0»",
      chooseInsertion: "Choisir l’insertion",
      viewInsertion: "Voir l’insertion",
    },
    apps: {
      title: "Par application",
      addButton: "Ajouter une application",
      pickerTitle: "Choisissez une application",
      pickerLoading: "Lecture des applications…",
      addedAnnouncement: "{name} a maintenant son propre style.",
      removedAnnouncement: "{name} suit de nouveau le réglage général.",
      removeButton: "Retirer",
      profileLegend: "Profil",
      faithfulNote: "En Fidèle, les règles ci-dessous sont ignorées pour {name}.",
      optionOn: "Avec",
      optionOff: "Sans",
      instructionsLegend: "Consignes Rambler",
      instructionsInheritActive: "actives",
      instructionsInheritNone: "aucune",
      instructionsNone: "Aucune",
      instructionsCustom: "Personnalisée",
      instructionsForApp: "Consigne Rambler pour {name}",
      instructionsPlaceholder: "Ex.\u00A0: Ton et format souhaités dans {name}.",
      saveInstruction: "Enregistrer la consigne",
      previewRaw: "Reconnu",
      previewResult: "Inséré dans {name}",
    },
  },
  history: {
    title: "Historique",
    loading: "Chargement de l’historique…",
    lead: "Retrouvez le texte de vos dernières dictées. Seul le texte est conservé, sur ce PC, protégé par votre compte Windows. Aucun son n’est enregistré.",
    leadLinux:
      "Retrouvez le texte de vos dernières dictées. Seul le texte est conservé, sur ce PC, protégé par votre trousseau système. Aucun son n’est enregistré.",
    leadMacos:
      "Retrouvez le texte de vos dernières dictées. Seul le texte est conservé, sur ce Mac, protégé par le trousseau macOS. Aucun son n’est enregistré.",
    statusErrorTitle: "L’état de l’historique n’a pas pu être lu.",
    ephemeralTitle: "Historique suspendu pour cette session",
    ephemeralP1:
      "Sambler fonctionne en session éphémère\u00A0: son dossier de données n’est pas inscriptible. Les réglages et les textes récents restent en mémoire et rien n’est archivé jusqu’à la fermeture.",
    ephemeralP2:
      "Pour retrouver l’historique, extrayez Sambler dans un dossier où vous pouvez écrire, puis relancez-le.",
    listHeading: "Dictées enregistrées",
    searchLabel: "Rechercher dans l’historique",
    searchPlaceholder: "Rechercher dans l’historique",
    searchButton: "Rechercher",
    clearSearchButton: "Effacer la recherche",
    searchClearedAnnouncement: "Recherche effacée.",
    listReadErrorFallback: "L’historique n’a pas pu être lu.",
    emptySearchTitle: "Rien trouvé",
    emptySearchHint: "Aucune dictée ne correspond à cette recherche.",
    emptyTitle: "Aucune dictée enregistrée pour le moment.",
    emptyHint: "Vos prochaines dictées apparaîtront ici, jour par jour, pendant {days}.",
    copyNote:
      "Copier remplace le contenu actuel du presse-papiers. La copie est exclue de l’historique du presse-papiers de Windows (Win+V).",
    copyNoteLinux:
      "Copier remplace le contenu actuel du presse-papiers. La copie reste à l’écart de l’historique du presse-papiers.",
    shownCountSrOne: "1 dictée affichée.",
    shownCountSrMany: "{count} dictées affichées.",
    loadMore: "Afficher plus",
    loadedMoreOne: "1 dictée de plus affichée.",
    loadedMoreMany: "{count} dictées de plus affichées.",
    retentionCardTitle: "Conservation",
    keepSwitchLabel: "Conserver mes dictées sur ce PC",
    keepSwitchLabelMacos: "Conserver mes dictées sur ce Mac",
    keepSwitchDesc:
      "Texte seulement, jamais le son. Les dictées restent sur ce PC, chiffrées pour votre compte Windows, puis sont effacées après la durée choisie. La reconnaissance se fait chez Google, que l’historique soit activé ou non.",
    keepSwitchDescLinux:
      "Texte seulement, jamais le son. Les dictées restent sur ce PC, chiffrées dans votre trousseau système, puis sont effacées après la durée choisie. La reconnaissance se fait chez Google, que l’historique soit activé ou non.",
    keepSwitchDescMacos:
      "Texte seulement, jamais le son. Les dictées restent sur ce Mac, chiffrées dans le trousseau macOS, puis sont effacées après la durée choisie. La reconnaissance se fait chez Google, que l’historique soit activé ou non.",
    enabledAnnouncement: "Historique activé.",
    disabledAnnouncement: "Historique désactivé.",
    retentionLegend: "Durée de conservation",
    retentionDesc:
      "7 jours par défaut. Une durée plus courte s’applique aussitôt aux dictées déjà enregistrées.",
    skipNextLabel: "Sans historique pour la prochaine dictée",
    skipNextDesc:
      "La prochaine dictée ne sera pas enregistrée, puis l’historique reprend normalement.",
    skipNextOnAnnouncement: "La prochaine dictée ne sera pas enregistrée.",
    skipNextOffAnnouncement: "La prochaine dictée sera enregistrée.",
    keptUntilExpiryNote:
      " Elles restent jusqu’à leur expiration\u00A0; «\u00A0Tout effacer\u00A0» les supprime maintenant.",
    clearAllButton: "Tout effacer",
    clearAllQuestionOne: "Effacer définitivement la dictée enregistrée\u00A0?",
    clearAllQuestionMany: "Effacer définitivement les {count} dictées enregistrées\u00A0?",
    clearAllConfirm: "Effacer définitivement",
    disableAndClearButton: "Désactiver et effacer",
    disableAndClearQuestion:
      "Désactiver l’historique et effacer définitivement toutes les dictées enregistrées\u00A0?",
    clearedAnnouncement: "Historique effacé.",
    disabledAndClearedAnnouncement: "Historique désactivé et effacé.",
    offTitle: "L’historique est désactivé",
    offHint:
      "Activez «\u00A0Conserver mes dictées sur ce PC\u00A0» pour retrouver vos prochaines dictées ici, pendant {days}.",
    offHintMacos:
      "Activez «\u00A0Conserver mes dictées sur ce Mac\u00A0» pour retrouver vos prochaines dictées ici, pendant {days}.",
    item: {
      unreadable:
        "Texte illisible sous ce compte Windows\u00A0: la dictée est conservée mais ne peut pas être affichée ici.",
      unreadableLinux:
        "Texte illisible avec ce trousseau système\u00A0: la dictée est conservée mais ne peut pas être affichée ici.",
      unreadableMacos:
        "Texte illisible avec ce trousseau macOS\u00A0: la dictée est conservée mais ne peut pas être affichée ici.",
      copy: "Copier",
      delete: "Supprimer",
      ofDateSr: " la dictée du {date}",
      copiedFeedback: "Copiée.",
      copiedAnnouncement: "Dictée copiée dans le presse-papiers.",
      deletedAnnouncement: "Dictée supprimée.",
    },
  },
  dictionary: {
    title: "Dictionnaire",
    lead: "Apprenez à Sambler vos noms propres, sigles et termes métier\u00A0: vos mots actifs sont transmis à Rambler comme indices de reconnaissance et appliqués localement à la prochaine dictée. Ils sont stockés chiffrés pour votre compte Windows.",
    leadLinux:
      "Apprenez à Sambler vos noms propres, sigles et termes métier\u00A0: vos mots actifs sont transmis à Rambler comme indices de reconnaissance et appliqués localement à la prochaine dictée. Ils sont stockés chiffrés dans votre trousseau système.",
    leadMacos:
      "Apprenez à Sambler vos noms propres, sigles et termes métier\u00A0: vos mots actifs sont transmis à Rambler comme indices de reconnaissance et appliqués localement à la prochaine dictée. Ils sont stockés chiffrés dans le trousseau macOS.",
    tryPlaceholder: "par exemple\u00A0: réunion projet mélusine jeudi",
  },
  shortcuts: {
    title: "Raccourcis vocaux",
    lead: "Dites un déclencheur pour insérer le texte choisi, tel quel, même sur plusieurs lignes\u00A0: une signature, une adresse, une formule. Vos expressions restent sur ce PC, chiffrées pour votre compte Windows.",
    leadLinux:
      "Dites un déclencheur pour insérer le texte choisi, tel quel, même sur plusieurs lignes\u00A0: une signature, une adresse, une formule. Vos expressions restent sur ce PC, chiffrées dans votre trousseau système.",
    leadMacos:
      "Dites un déclencheur pour insérer le texte choisi, tel quel, même sur plusieurs lignes\u00A0: une signature, une adresse, une formule. Vos expressions restent sur ce Mac, chiffrées dans le trousseau macOS.",
    tryPlaceholder: "par exemple\u00A0: merci insère ma signature",
  },
} as const;

export const SCREENS_EN: DeepStringRecord<typeof SCREENS_FR> = {
  common: {
    loading: "Loading…",
    retry: "Retry",
    cancel: "Cancel",
    save: "Save",
    clear: "Clear",
    close: "Close",
  },
  home: {
    srTitle: "Home, ",
    lastDictationHeading: "Last dictation",
  },
  firstRun: {
    steps: {
      consent: "Activation",
      appearance: "Appearance",
      microphone: "Microphone",
      access: "Rambler access",
      try: "Try it",
    },
    stepsAriaLabel: "Setup steps",
    stepDoneSr: " (completed)",
    stepCounter: "Step {current} of {total}",
    close: "Close setup",
    back: "Back",
    continue: "Continue",
    later: "Later",
    finish: "Finish setup",
    languageSwitcherLabel: "Interface language",
    consent: {
      title: "Your voice is sent to Google while you speak",
      lead: "Sambler transcribes exclusively with Rambler, Google’s speech recognition service. Nothing is sent until you enable dictation.",
      sentTitle: "What Google receives",
      sentItem1: "Your voice audio during dictation, and any audio files you choose to transcribe.",
      sentItem2:
        "Your chosen language, dictionary words or Rambler instructions (if configured), and technical parameters.",
      sentItem3: "Session access credentials for Rambler.",
      sentItem4: "Your connection’s IP address.",
      keptTitle: "What stays on this PC",
      keptTitleMacos: "What stays on this Mac",
      keptItem1: "The name of the app and the title of the window you are typing in.",
      keptItem2: "The text of your documents, your selection, and your clipboard.",
      keptItem3: "The microphone test: it measures audio level locally without sending anything.",
      keptItem4: "No audio recordings are ever kept.",
      cancelStrong: "Cancelling",
      cancelNote:
        " a dictation, or disabling transmission in Settings, immediately stops recording and sending. Anything already sent remains with the service. Retention and usage terms follow those of your Rambler access provider.",
      alreadyEnabled:
        "Dictation with Rambler is enabled on this PC (you can turn it off in Settings, Privacy).",
      alreadyEnabledMacos:
        "Dictation with Rambler is enabled on this Mac (you can turn it off in Settings, Privacy).",
      enableButton: "Enable dictation with Rambler",
      enabledAnnouncement: "Dictation with Rambler enabled.",
    },
    appearance: {
      title: "Choose your look",
      lead: "Everything updates live. Change it anytime in Settings, Appearance.",
    },
    microphone: {
      title: "Choose your microphone",
      lead: "Test the level: speak for a few seconds and watch the bars move. This test sends nothing.",
    },
    access: {
      title: "Rambler access",
      loadFailed: "Could not read the access status.",
      configuredLead: "Service access is configured on this PC.",
      configuredLeadMacos: "Service access is configured on this Mac.",
      setupLead:
        "Sambler needs your service access credentials. They are sent once to the native layer of the app and never displayed again.",
      submitLabel: "Save and continue",
      asideNoAccess:
        "Without access, dictation will stay unavailable. You can configure it later in Settings.",
    },
    try: {
      title: "Try a sentence",
      sentence: "See you Thursday at 2 pm",
      holdBefore: "Hold ",
      holdMiddle: ", say ",
      holdAfter: ", then release.",
      smartBefore: "Hold or tap ",
      smartMiddle: ", say ",
      smartAfter: ", then release or press again.",
      toggleBefore: "Press ",
      toggleMiddle: ", say ",
      toggleAfter: ", then press again.",
      quoteOpen: "“",
      quoteClose: "”",
      dictateInSambler: "Dictate in Sambler, without a shortcut",
      outcomeHeading: "Try result",
      obtainedTitle: "Recognized text",
      shortcutCardTitle: "Shortcut and gesture",
      shortcutCardHint:
        "Change your shortcut right now if you prefer a different combination or a dedicated key.",
      shortcutLabel: "Shortcut",
      gestureLegend: "Gesture",
      gestureHold: "Hold",
      gestureToggle: "Toggle",
      gestureSmart: "Smart",
      cancelHintBefore: "To cancel during the test, press ",
      cancelHintAfter: " or choose “Cancel”.",
    },
  },
  settings: {
    title: "Settings",
    lead: "Every change is saved right away and applies to your next dictation. Turning off dictation with Rambler takes effect immediately.",
    loading: "Loading settings…",
    loadFailed: "Could not load settings.",
    tocAriaLabel: "Settings sections",
    sections: {
      appearance: "Appearance",
      microphone: "Microphone",
      shortcut: "Shortcut",
      language: "Language",
      insertion: "Insertion",
      destination: "Destination",
      indicator: "Dictation bar",
      recents: "Recents",
      startup: "Startup",
      access: "Rambler access",
      privacy: "Privacy",
    },
    microphone: {
      title: "Microphone",
      accessDenied: "Windows is blocking microphone access for desktop apps.",
      accessDeniedLinux: "The system is blocking microphone access.",
      accessDeniedMacos:
        "macOS is blocking microphone access. Allow Sambler in System Settings → Privacy & Security → Microphone.",
      audioModeLegend: "Windows audio processing",
      audioSpeechLabel: "Windows speech (recommended)",
      audioSpeechDesc:
        "Enables Windows speech capture (beamforming, automatic gain, and noise reduction) on laptop microphones.",
      audioRawLabel: "Raw signal (USB / XLR mic)",
      audioRawDesc:
        "Bypasses Windows processing for external or studio microphones that are already tuned.",
      warmModeLegend: "Microphone responsiveness",
      warmAfterUseLabel: "Ready 20 s after dictation (recommended)",
      warmAfterUseDesc:
        "Keeps the mic open for 20 s after a dictation for follow-ups without clipping the start. The rest of the time it does not listen: it is only ready to start fast (over Bluetooth, it is closed).",
      warmAfterUseDescLinux:
        "Keeps the mic open for 20 s after a dictation for follow-ups without clipping the start, then closes it (over Bluetooth, it closes right away).",
      warmPreRollLabel: "Instant pre-roll (300 ms in memory)",
      warmPreRollDesc:
        "Captures the very start of your first word on wired mics (Windows mic indicator stays active, auto-pauses on Bluetooth, cleared on lock).",
      warmPreRollLabelLinux: "Instant pre-roll (220 ms in memory)",
      warmPreRollDescLinux:
        "Captures the very start of your first word in a 220 ms in-RAM buffer (zeroed on stop and session lock).",
      warmPreRollLabelMacos: "Instant pre-roll (220 ms in memory)",
      warmPreRollDescMacos:
        "Captures the very start of your first word in a 220 ms in-RAM buffer (macOS mic indicator stays active, zeroed on stop and lock).",
      warmOnDemandLabel: "On demand",
      warmOnDemandDesc:
        "Opens the microphone only when you start dictating (may add a short startup delay).",
    },
    shortcut: {
      title: "Shortcut and gesture",
      gestureLegend: "Gesture",
      holdLabel: "Hold to speak",
      holdDesc: "Hold the shortcut down while you speak, and release to finish.",
      toggleLabel: "Toggle (press to start, press again to stop)",
      toggleDesc: "Press once to start speaking, and press a second time to finish.",
      smartLabel: "Smart (hold or quick tap)",
      smartDesc:
        "A quick tap leaves the mic open; holding it down stops as soon as you release.",
      cancelWithEscapeLabel: "Cancel with Esc during dictation",
      cancelWithEscapeDesc: "Esc is only captured during a dictation; nothing is inserted.",
    },
    language: {
      title: "Language",
      desc: "The language Sambler listens for, locked in at the start of each dictation. Every language supported by Rambler is available.",
      uiLanguageLabel: "Interface language",
      uiLanguageDesc: "Applies immediately to all windows and the dictation bar, with no restart.",
      uiLanguageSystem: "Follow Windows",
      uiLanguageSystemLinux: "Follow system",
      uiLanguageSystemMacos: "Follow macOS",
      uiLanguageFr: "Français",
      uiLanguageEn: "English",
      quickGroupAria: "Common languages",
      quickLabel: "Quick pick:",
      dictationLabel: "Dictation language",
    },
    insertion: {
      title: "Insertion",
      desc: "How text is inserted into browsers, Outlook, and web apps. Notepad, WordPad, and Word always receive it directly.",
      descLinux: "How text is inserted into applications.",
      waylandNote:
        "On Wayland, Sambler uses paste (or auto-copy): character-by-character typing is not available.",
      legend: "Insertion method",
    },
    destination: {
      title: "Destination",
      legend: "Where to insert text",
      disabledPrefix: "Has no effect while text is always kept in Sambler. ",
      alwaysKeepLabel: "Always keep text in Sambler",
      alwaysKeepDesc:
        "Text is never inserted into the field: it waits for you in Recents, ready to copy.",
    },
    indicator: {
      title: "Dictation bar",
      desc: "The small floating bar that shows when Sambler is listening.",
      soundLabel: "Start and stop sound",
      soundDesc: "A subtle chime signals when listening starts and when dictation finishes.",
      positionLabel: "Bar position",
      positionBottomCenter: "Bottom center of the screen",
      positionTopCenter: "Top center of the screen",
      positionNearCursor: "Near the cursor",
    },
    recents: {
      title: "Recents",
      desc: "No audio is recorded. Recent texts stay in memory only; locking Windows or quitting Sambler clears them.",
      descLinux:
        "No audio is recorded. Recent texts stay in memory only; locking your session or quitting Sambler clears them.",
      descMacos:
        "No audio is recorded. Recent texts stay in memory only; locking your Mac or quitting Sambler clears them.",
      durationLegend: "Keep recent texts for",
      hasItems: "Recent texts are currently in memory.",
      empty: "No recent texts in memory.",
      clearDesc: "Clear them immediately without waiting for them to expire.",
      clearButton: "Clear now",
      clearedAnnouncement: "Recent texts cleared.",
    },
    startup: {
      title: "Startup",
      label: "Start with Windows",
      labelLinux: "Start at login",
      labelMacos: "Open at login",
      desc: "Sambler launches when you sign in, quietly in the system tray. Off by default.",
      descMacos: "Sambler launches when you log in, quietly in the menu bar. Off by default.",
      enabledAnnouncement: "Start with Windows enabled.",
      disabledAnnouncement: "Start with Windows disabled.",
      enabledAnnouncementLinux: "Start at login enabled.",
      disabledAnnouncementLinux: "Start at login disabled.",
      portableError:
        "The portable edition never registers at startup on this PC: launch Sambler from its folder whenever you need it.",
      portableErrorMacos:
        "The portable edition never registers at startup on this Mac: launch Sambler from its folder whenever you need it.",
      fallbackError: "Could not update Start with Windows.",
      fallbackErrorLinux: "Could not update Start at login.",
    },
    access: {
      title: "Rambler access",
      desc: "Credentials are never displayed again. Only the service address is visible.",
      loadFailed: "Could not read the access status.",
      envHint:
        "These values come from Windows environment variables. Entering another access overrides them for Sambler.",
      envHintLinux:
        "These values come from RAMBLER_* environment variables. Entering another access overrides them for Sambler.",
      builtinHint:
        "Sambler uses its built-in access: nothing to enter. Only replace it here if asked to.",
      submitReplace: "Replace access",
      submitSave: "Save access",
      editButton: "Edit access",
      configureButton: "Configure access",
      clearButton: "Remove access",
      clearedAnnouncement: "Rambler access removed.",
    },
    privacy: {
      title: "Privacy",
      consentLabel: "Dictation with Rambler (Google)",
      consentDesc:
        "Your voice is sent to Google while you speak, along with any audio files you choose to transcribe. Turning this off immediately stops any active dictation or transcription.",
      enabledAnnouncement: "Dictation with Rambler enabled.",
      disabledAnnouncement: "Dictation with Rambler disabled. Nothing more will be sent.",
      sentTitle: "What Google receives",
      sentBody:
        "Your voice while dictating, your language, session credentials, plus your dictionary words and Rambler instructions if configured. Audio files you choose to transcribe are also sent.",
      keptTitle: "What stays on this PC",
      keptTitleMacos: "What stays on this Mac",
      keptBody:
        "Your document text, window titles, clipboard, voice shortcuts, and dictation history.",
      historyLabel: "Dictation history",
      historyEnabledDesc: "Enabled: text is kept encrypted on this PC.",
      historyEnabledDescMacos: "Enabled: text is kept encrypted on this Mac.",
      historyDisabledDesc: "Off.",
      manageHistoryButton: "Manage history",
      tourLabel: "Walkthrough",
      tourDesc: "What Google receives, microphone setup, access, and a guided try.",
      reviewTourButton: "Review setup",
    },
  },
  style: {
    title: "Style",
    loadFailed: "Could not load settings.",
    lead: "Choose how your spoken words become text. Sambler never changes your words: at most it cleans up punctuation, spacing, and capitalization. Applies to your next dictation.",
    profileCardTitle: "Your style",
    profileLegend: "Style",
    naturalRulesTitle: "Natural style rules",
    naturalRulesIgnored: "These rules are ignored in Faithful mode.",
    naturalRulesDesc: "Three light adjustments, each reversible.",
    previewTitle: "Preview",
    previewDesc: "Without opening the mic, using your current settings, dictionary words, and shortcuts.",
    sampleLabel: "Sentence as Rambler would recognize it",
    sampleReset: "Reset to example sentence",
    instructions: {
      title: "Rambler instructions (optional)",
      faithfulNote:
        "Ignored in Faithful mode: Rambler’s transcription is used without extra instructions.",
      presetsAria: "Example Rambler instructions",
      fieldLabel: "Instruction sent to Rambler",
      placeholder:
        "e.g. When I list several points, format them as a clean bulleted list.",
      savedAnnouncement: "Rambler instructions saved.",
      clearedAnnouncement: "Rambler instructions cleared.",
    },
    commands: {
      title: "Voice commands",
      switchLabel: "Use voice commands",
      youSay: "You say",
      samblerWrites: "Sambler writes",
      quoteOpen: "“",
      quoteClose: "”",
      chooseInsertion: "Choose insertion",
      viewInsertion: "View insertion",
    },
    apps: {
      title: "Per application",
      addButton: "Add an application",
      pickerTitle: "Choose an application",
      pickerLoading: "Loading applications…",
      addedAnnouncement: "{name} now has its own style.",
      removedAnnouncement: "{name} follows the global setting again.",
      removeButton: "Remove",
      profileLegend: "Profile",
      faithfulNote: "In Faithful mode, the rules below are ignored for {name}.",
      optionOn: "On",
      optionOff: "Off",
      instructionsLegend: "Rambler instructions",
      instructionsInheritActive: "active",
      instructionsInheritNone: "none",
      instructionsNone: "None",
      instructionsCustom: "Custom",
      instructionsForApp: "Rambler instruction for {name}",
      instructionsPlaceholder: "e.g. Desired tone and formatting in {name}.",
      saveInstruction: "Save instruction",
      previewRaw: "Recognized",
      previewResult: "Inserted in {name}",
    },
  },
  history: {
    title: "History",
    loading: "Loading history…",
    lead: "Find the text of your recent dictations. Only text is kept, stored on this PC and protected by your Windows account. No audio is ever recorded.",
    leadLinux:
      "Find the text of your recent dictations. Only text is kept, stored on this PC and protected by your system keyring. No audio is ever recorded.",
    leadMacos:
      "Find the text of your recent dictations. Only text is kept, stored on this Mac and protected by macOS Keychain. No audio is ever recorded.",
    statusErrorTitle: "Could not read the history status.",
    ephemeralTitle: "History paused for this session",
    ephemeralP1:
      "Sambler is running in an ephemeral session: its data folder is not writable. Settings and recent texts stay in memory, and nothing is archived until exit.",
    ephemeralP2:
      "To enable history, extract Sambler into a writable folder and restart it.",
    listHeading: "Saved dictations",
    searchLabel: "Search history",
    searchPlaceholder: "Search history",
    searchButton: "Search",
    clearSearchButton: "Clear search",
    searchClearedAnnouncement: "Search cleared.",
    listReadErrorFallback: "Could not read history.",
    emptySearchTitle: "Nothing found",
    emptySearchHint: "No dictations match this search.",
    emptyTitle: "No saved dictations yet.",
    emptyHint: "Your upcoming dictations will appear here, day by day, for {days}.",
    copyNote:
      "Copying replaces your current clipboard contents. Copied text is excluded from Windows clipboard history (Win+V).",
    copyNoteLinux:
      "Copying replaces your current clipboard contents. Copied text stays out of clipboard history.",
    shownCountSrOne: "1 dictation shown.",
    shownCountSrMany: "{count} dictations shown.",
    loadMore: "Show more",
    loadedMoreOne: "1 more dictation shown.",
    loadedMoreMany: "{count} more dictations shown.",
    retentionCardTitle: "Retention",
    keepSwitchLabel: "Keep my dictations on this PC",
    keepSwitchLabelMacos: "Keep my dictations on this Mac",
    keepSwitchDesc:
      "Text only, never audio. Dictations stay on this PC, encrypted for your Windows account, and are deleted after the chosen period. Speech recognition happens on Google’s servers whether history is on or off.",
    keepSwitchDescLinux:
      "Text only, never audio. Dictations stay on this PC, encrypted in your system keyring, and are deleted after the chosen period. Speech recognition happens on Google’s servers whether history is on or off.",
    keepSwitchDescMacos:
      "Text only, never audio. Dictations stay on this Mac, encrypted in macOS Keychain, and are deleted after the chosen period. Speech recognition happens on Google’s servers whether history is on or off.",
    enabledAnnouncement: "History enabled.",
    disabledAnnouncement: "History disabled.",
    retentionLegend: "Retention period",
    retentionDesc:
      "7 days by default. A shorter duration applies immediately to already saved dictations.",
    skipNextLabel: "Skip history for next dictation",
    skipNextDesc:
      "The next dictation won’t be saved, then history resumes normally.",
    skipNextOnAnnouncement: "The next dictation will not be saved.",
    skipNextOffAnnouncement: "The next dictation will be saved.",
    keptUntilExpiryNote:
      " They remain until they expire; “Clear all” removes them now.",
    clearAllButton: "Clear all",
    clearAllQuestionOne: "Permanently delete the saved dictation?",
    clearAllQuestionMany: "Permanently delete all {count} saved dictations?",
    clearAllConfirm: "Delete permanently",
    disableAndClearButton: "Disable and clear",
    disableAndClearQuestion:
      "Disable history and permanently delete all saved dictations?",
    clearedAnnouncement: "History cleared.",
    disabledAndClearedAnnouncement: "History disabled and cleared.",
    offTitle: "History is off",
    offHint:
      "Turn on “Keep my dictations on this PC” to see your upcoming dictations here for {days}.",
    offHintMacos:
      "Turn on “Keep my dictations on this Mac” to see your upcoming dictations here for {days}.",
    item: {
      unreadable:
        "Text unreadable under this Windows account: the dictation is kept but cannot be displayed here.",
      unreadableLinux:
        "Text unreadable under this system keyring: the dictation is kept but cannot be displayed here.",
      unreadableMacos:
        "Text unreadable under this macOS Keychain: the dictation is kept but cannot be displayed here.",
      copy: "Copy",
      delete: "Delete",
      ofDateSr: " dictation from {date}",
      copiedFeedback: "Copied.",
      copiedAnnouncement: "Dictation copied to clipboard.",
      deletedAnnouncement: "Dictation deleted.",
    },
  },
  dictionary: {
    title: "Dictionary",
    lead: "Teach Sambler your proper nouns, acronyms, and domain terms: active words are sent to Rambler as recognition hints and applied locally on your next dictation. They are stored encrypted for your Windows account.",
    leadLinux:
      "Teach Sambler your proper nouns, acronyms, and domain terms: active words are sent to Rambler as recognition hints and applied locally on your next dictation. They are stored encrypted in your system keyring.",
    leadMacos:
      "Teach Sambler your proper nouns, acronyms, and domain terms: active words are sent to Rambler as recognition hints and applied locally on your next dictation. They are stored encrypted in macOS Keychain.",
    tryPlaceholder: "for example: project melusine meeting Thursday",
  },
  shortcuts: {
    title: "Voice shortcuts",
    lead: "Say a trigger phrase to insert the exact text you want, even across multiple lines: a signature, an address, or a template. Your shortcuts stay on this PC, encrypted for your Windows account.",
    leadLinux:
      "Say a trigger phrase to insert the exact text you want, even across multiple lines: a signature, an address, or a template. Your shortcuts stay on this PC, encrypted in your system keyring.",
    leadMacos:
      "Say a trigger phrase to insert the exact text you want, even across multiple lines: a signature, an address, or a template. Your shortcuts stay on this Mac, encrypted in macOS Keychain.",
    tryPlaceholder: "for example: thanks insert my signature",
  },
};

export const SCREENS = { fr: SCREENS_FR, en: SCREENS_EN } as const;
