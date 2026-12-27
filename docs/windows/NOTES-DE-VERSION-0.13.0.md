# Sambler 0.13.0 pour Windows

**Dictez au curseur dans l'application active, avec Rambler/Jetson de Google comme unique moteur.** Maintenez `Ctrl+Win`, parlez, relâchez : le texte arrive d'un bloc là où vous écrivez.

| Fichier | Usage |
| --- | --- |
| `Sambler-0.13.0-windows-x64-setup.exe` | Installation pour votre compte Windows, sans droits administrateur. |
| `Sambler-0.13.0-windows-x64-portable.zip` | Extraire le dossier `Sambler` et lancer `Sambler.exe`. Les réglages restent dans `Data\`. |

Prérequis : Windows 11 x64 avec WebView2 (inclus dans Windows 11) et une connexion Internet. **Rien à saisir au premier lancement** : un accès Rambler est intégré à l'application.

## Nouveautés de 0.13.0

- **Raccourci par défaut à 2 touches (`Ctrl+Win`) et crochet clavier natif Windows (`WH_KEYBOARD_LL`)** : démarrage instantané dans n'importe quel ordre d'appui, sans ouvrir le menu Démarrer, tout en préservant les raccourcis système Windows (`Win+D`, `Win+L`, `Ctrl+Win+←/→/D/F4`, etc.). Accès rapides en 1 clic (`Ctrl+Win`, `Alt+Espace`, `Ctrl Droit`, `Alt Droit`, `Verr Maj`), modifiable dès la prise en main ou dans Réglages. Les anciens profils sur `Ctrl+Maj+F2` restent compatibles.
- **Geste Intelligent (mains libres ou appui maintenu)** : un appui court passe en mains libres, un appui maintenu s'arrête au relâchement (en plus des modes Maintenir et Bascule).
- **Audio et fluidité Windows 11** : capture vocale Windows (`AudioCategory_Speech` par défaut, mode `Signal brut` pour micro USB/XLR), encodage Opus 48 kbps VBR, micro maintenu prêt 20 s après dictée (ou pré-tampon 300 ms optionnel en RAM sur micro filaire) pour ne plus couper le début des phrases.
- **Qualité de transcription et consignes Rambler** : langue française par défaut, envoi des mots du dictionnaire en aide à la reconnaissance (`bias_terms`), et nouvelles **Consignes Rambler** globales ou par application (listes à puces, ton professionnel, concision…) sans clé API supplémentaire.
- **Toutes les langues prises en charge par Rambler (40 options)** : français, automatique (FR/EN), anglais, allemand, arabe, coréen, espagnol, hindi, italien, japonais, portugais, russe, les langues indiennes prises en charge (bengali, gujarati, kannada, malayalam, marathi, ourdou, pendjabi, tamoul, télougou) ainsi que 19 autres langues via le mode multilingue (chinois, néerlandais, polonais, turc, ukrainien, vietnamien, etc.), avec prise en charge RTL (`dir="auto"`), CJK/thaï, turc et grec.
- **Nouvelle barre flottante « Grains Obsidienne »** : capsule mate discrète de 28 px de haut à ressorts Canvas HiDPI (0 % CPU au repos), état de préparation calme, réaction fluide à la voix et coche émeraude à l'insertion.
- **Thèmes et palettes personnalisables** : « Doux et rond » (par défaut), « Verre et aurore » et « Obsidienne », chacun personnalisable avec une palette de 3 couleurs (roue chromatique, palettes prêtes et palettes enregistrées), accessible dès la prise en main et dans Réglages › Apparence.
- **Confidentialité et robustesse renforcées** : mise à niveau du consentement (v2) couvrant le dictionnaire, les consignes et la transcription de fichiers audio ; purge complète du fichier de sauvegarde `.bak` lors de la suppression définitive d'une note du Carnet ; préservation des réglages si une langue inconnue apparaît dans `settings.json`.

## À savoir

- **L'accès Rambler intégré est lisible dans le code et dans les fichiers de l'application.** Si Google le révoque ou le restreint, la dictée s'arrête pour toutes les installations : saisissez alors un autre accès dans Réglages › Accès à Rambler, sans réinstaller.
- **Mise à jour depuis 0.12.x** : la version 0.13.0 demande une nouvelle confirmation rapide du consentement afin de couvrir l'envoi facultatif de votre dictionnaire et de vos consignes Rambler.
- Brave, juste après y être passé, peut ne pas exposer son champ à temps : le texte va dans Récents. Contournement : lancer Brave avec `--force-renderer-accessibility`.
- Exécutables non signés : SmartScreen peut afficher un avertissement (« Informations complémentaires » → « Exécuter quand même »). Vérifiez `SHA256SUMS.txt`.

Code source sous licence MIT ; Opus, les polices et les autres composants tiers gardent leurs licences.
