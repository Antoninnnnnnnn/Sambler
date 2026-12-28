# Sambler 0.16.1 — Windows 10/11, Linux & macOS (FR / EN)

**Dictez au curseur dans n'importe quelle application sur Windows 10/11, Linux (X11 & Wayland) et macOS 13+ (Apple Silicon & Intel), avec Rambler/Jetson de Google comme unique moteur.** Maintenez `Ctrl+Win` (Windows), `Ctrl+Super` (Linux) ou `Ctrl+Cmd` / `⌃⌘` (macOS), parlez, relâchez : le texte arrive d'un bloc là où vous écrivez.

**Dictate at your cursor in any app on Windows 10/11, Linux (X11 & Wayland) and macOS 13+ (Apple Silicon & Intel), powered by Google's Rambler/Jetson.** Hold `Ctrl+Win` (Windows), `Ctrl+Super` (Linux) or `Ctrl+Cmd` / `⌃⌘` (macOS), speak, release: your text lands right where you type.

## Fichiers de cette version / Release files

| Fichier / File | Plateforme / Usage |
| --- | --- |
| `Sambler-0.16.1-windows-x64-setup.exe` | **Windows 10 / 11 x64** — Installateur utilisateur sans droits administrateur / Per-user Windows installer, no admin rights required. |
| `Sambler-0.16.1-windows-x64-portable.zip` | **Windows 10 / 11 x64 (portable)** — Extraire et lancer `Sambler.exe` (`Data\`) / Extract and run `Sambler.exe` (settings stay in `Data\`). |
| `Sambler_0.16.1_universal.dmg` | **macOS 13+ (Apple Silicon M1–M4 & Intel)** — Image disque Universelle (signature ad-hoc + Hardened Runtime). Glissez `Sambler.app` dans Applications. |
| `Sambler_0.16.1_universal.app.tar.gz` | **macOS 13+ (archive `.app`)** — Archive directe de `Sambler.app` Universelle. |
| `Sambler_0.16.1_amd64.deb` | **Linux (Ubuntu / Debian / Mint / Pop!_OS)** — Paquet `.deb` incluant `sambler-setup-wayland`. |
| `Sambler-0.16.1-1.x86_64.rpm` | **Linux (Fedora / openSUSE / RHEL)** — Paquet `.rpm` avec dépendances runtime et `sambler-setup-wayland`. |
| `Sambler_0.16.1_amd64.AppImage` | **Linux (universel / portable)** — Binaire autonome sans installation. |
| `sambler-setup-wayland` | **Linux Wayland (optionnel)** — Utilitaire réversible (`enable` / `disable` / `status`) pour les utilisateurs AppImage voulant activer le collage automatique `evdev`+`uinput`. |
| `SHA256SUMS.txt` | Empreintes SHA-256 de tous les fichiers Windows, macOS et Linux. |

## Nouveautés de 0.16.1

**Écrire dans l'application**
- **Brave, Chrome, Edge et applications Electron (Windows)** : leurs champs sont reconnus sans option de lancement.
- **Vous changez de fenêtre pendant que Sambler écrit ?** Le texte est copié, puis collé tout seul si vous revenez dans le même champ dans les deux minutes. Sambler ne le colle jamais dans un autre onglet, ni si vous avez déjà écrit dans le champ.
- **Deux dictées à la suite sont séparées par une espace**, si le curseur n'a pas bougé et qu'elle manque.
- Garder `Ctrl` enfoncé n'empêche plus le collage sous Windows.
- macOS et Linux : le texte ne part plus dans un autre champ de la même fenêtre.

**Dicter**
- **Les phrases courtes gardent tous leurs mots.**
- Le micro reste préparé, sans écouter, pour démarrer plus vite (Windows et macOS).
- Une phrase dite trop tôt, pendant que la précédente se termine, est signalée au lieu de disparaître. Un passage entendu mais non transcrit l'est aussi.
- Windows : `Ctrl`, `Alt` ou `Win` ne restent plus bloqués après une dictée (Espace ouvrait le choix de langue).
- La saisie d'un mot de passe est aussi surveillée entre deux dictées, tant que le micro est ouvert.

**Interface et données**
- Premier lancement sans défilement, changements de thème animés, liste des micros aux couleurs du thème, trois palettes par thème.
- Des réglages illisibles sur le moment ne sont plus remplacés par ceux d'origine, et un effacement d'historique qui échoue est signalé.

## What's new in 0.16.1

**Writing in your apps**
- **Brave, Chrome, Edge and Electron apps (Windows)**: their fields are recognised without any launch option.
- **Switched windows while Sambler was writing?** The text is copied, then pasted by itself if you return to the same field within two minutes. Never into another tab, nor if you already typed in that field.
- **Two dictations in a row are separated by a space**, when the caret has not moved and one is missing.
- Holding `Ctrl` no longer prevents pasting on Windows.
- macOS and Linux: the text no longer goes to another field of the same window.

**Dictating**
- **Short sentences keep all their words.**
- The microphone stays prepared, not listening, for a faster start (Windows and macOS).
- A sentence said too soon, while the previous one is finishing, is reported instead of vanishing. So is a passage that was heard but not transcribed.
- Windows: `Ctrl`, `Alt` or `Win` no longer stay stuck after a dictation (Space opened the language switcher).
- Password fields are also watched between two dictations, while the microphone is open.

**Interface and data**
- First run without scrolling, animated theme changes, themed microphone list, three palettes per theme.
- Settings that cannot be read for a moment are no longer replaced by the defaults, and a history deletion that fails is reported.

## À savoir / Good to know

- **L'accès Rambler intégré est lisible dans le code et les fichiers de l'application.** Si Google le révoque ou le restreint, saisissez un autre accès dans Réglages › Accès à Rambler, sans réinstaller.
- **macOS (sans certificat Apple Developer)** : le `.dmg` est signé en ad-hoc avec Hardened Runtime. Au premier lancement, si Gatekeeper bloque l'ouverture (ou indique que l'application est « endommagée » sur Apple Silicon), utilisez *Réglages Système › Confidentialité et sécurité › Ouvrir quand même* ou exécutez `xattr -cr /Applications/Sambler.app`. Après une mise à jour, si Accessibilité ne répond plus, retirez Sambler avec `−` puis rajoutez-le avec `+`. Voir `docs/macos/README.md`.
- **macOS et Linux** : ces versions passent les tests automatiques, mais les nouveautés de 0.16.1 n'y ont pas encore été essayées à la main / *0.16.1 passes the automated tests on macOS and Linux, but its changes have not been tried by hand there yet.*
- **Windows** : exécutables non signés (SmartScreen : « Informations complémentaires » → « Exécuter quand même » / *More info* → *Run anyway*). Vérifiez `SHA256SUMS.txt`.

Code source sous licence MIT ; Opus, Symphonia, ring, les polices et les autres composants tiers gardent leurs licences (`THIRD_PARTY_LICENSES.txt`).
