# Sambler 0.14.0 pour Windows (FR / EN)

**Dictez au curseur dans l'application active, avec Rambler/Jetson de Google comme unique moteur — désormais entièrement disponible en français et en anglais.** Maintenez `Ctrl+Win`, parlez, relâchez : le texte arrive d'un bloc là où vous écrivez.

**Dictate at your cursor in any Windows app, powered by Google's Rambler/Jetson — now completely localized in English and French.** Hold `Ctrl+Win`, speak, release: your text lands right where you type.

| Fichier / File | Usage |
| --- | --- |
| `Sambler-0.14.0-windows-x64-setup.exe` | Installation pour votre compte Windows, sans droits administrateur / Per-user Windows installer, no admin rights required. |
| `Sambler-0.14.0-windows-x64-portable.zip` | Extraire le dossier `Sambler` et lancer `Sambler.exe` (`Data\`) / Extract `Sambler` and run `Sambler.exe` (settings stay in `Data\`). |

Prérequis : Windows 11 x64 avec WebView2 (inclus dans Windows 11) et une connexion Internet. **Rien à saisir au premier lancement** : un accès Rambler est intégré à l'application.

## Nouveautés de 0.14.0 / What's new in 0.14.0

- **Application 100 % bilingue (Français & English)** : tous les écrans, la prise en main, les réglages, les 40 noms de langues, les 3 thèmes et 20 palettes, les messages d'erreur, le lecteur d'écran, la barre flottante « Grains Obsidienne », le menu de la zone de notification et les boîtes de dialogue natives sont intégralement disponibles en français et en anglais.
- **Détection automatique de Windows et changement à chaud** : la langue de l'interface suit automatiquement celle de Windows au premier lancement (`Suivre Windows` / `Follow Windows`), et peut être changée à tout moment dans **Réglages › Langue** ou dès la première étape de prise en main, sans redémarrer ni réinstaller.
- **Langue de dictée adaptée à une nouvelle installation** : sur un Windows anglophone (ou non francophone) sans profil existant, la dictée démarre directement en anglais (`English`). Les réglages des installations existantes ne sont jamais modifiés.
- **Commandes vocales en anglais (profil Natural)** : `new line` (`next line`, `line break`), `period new line` (`full stop new line`), `new paragraph` (`next paragraph`), `open quote(s)`, `close quote(s)`, `open paren(thesis)` et `close paren(thesis)`, avec les mêmes protections contre les faux déclenchements que le français (notamment après les déterminants comme *a new line*, *the next line*, *a new paragraph*). Fonctionne en anglais comme en mode automatique FR/EN.
- **Installateur NSIS bilingue automatique** : l'installateur et le désinstallateur détectent automatiquement la langue de Windows (français sur `fr-*`, anglais sur tout autre Windows) sans demander de choisir la langue.
- **Formats locaux anglais** : dates, heures, séparateurs de milliers (`1,234`), pluriels (`0 words` / `1 word`), noms de touches (`Shift`, `Space`, `Esc`, `Right Ctrl`, `Caps Lock`) et test automatisé garantissant qu'aucune traduction ne manque.

## À savoir / Good to know

- **L'accès Rambler intégré est lisible dans le code et dans les fichiers de l'application.** Si Google le révoque ou le restreint, la dictée s'arrête pour toutes les installations : saisissez alors un autre accès dans Réglages › Accès à Rambler, sans réinstaller.
- Exécutables non signés : SmartScreen peut afficher un avertissement (« Informations complémentaires » → « Exécuter quand même » / *More info* → *Run anyway*). Vérifiez `SHA256SUMS.txt`.

Code source sous licence MIT ; Opus, les polices et les autres composants tiers gardent leurs licences.
