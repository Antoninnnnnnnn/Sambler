# Sambler 0.16.0 — Windows 10/11, Linux & macOS (FR / EN)

**Dictez au curseur dans n'importe quelle application sur Windows 10/11, Linux (X11 & Wayland) et macOS 13+ (Apple Silicon & Intel), avec Rambler/Jetson de Google comme unique moteur.** Maintenez `Ctrl+Win` (Windows), `Ctrl+Super` (Linux) ou `Ctrl+Cmd` / `⌃⌘` (macOS), parlez, relâchez : le texte arrive d'un bloc là où vous écrivez.

**Dictate at your cursor in any app on Windows 10/11, Linux (X11 & Wayland) and macOS 13+ (Apple Silicon & Intel), powered by Google's Rambler/Jetson.** Hold `Ctrl+Win` (Windows), `Ctrl+Super` (Linux) or `Ctrl+Cmd` / `⌃⌘` (macOS), speak, release: your text lands right where you type.

## Fichiers de cette version / Release files

| Fichier / File | Plateforme / Usage |
| --- | --- |
| `Sambler-0.16.0-windows-x64-setup.exe` | **Windows 10 / 11 x64** — Installateur utilisateur sans droits administrateur / Per-user Windows installer, no admin rights required. |
| `Sambler-0.16.0-windows-x64-portable.zip` | **Windows 10 / 11 x64 (portable)** — Extraire et lancer `Sambler.exe` (`Data\`) / Extract and run `Sambler.exe` (settings stay in `Data\`). |
| `Sambler_0.16.0_universal.dmg` | **macOS 13+ (Apple Silicon M1–M4 & Intel)** — Image disque Universelle (signature ad-hoc + Hardened Runtime). Glissez `Sambler.app` dans Applications. |
| `Sambler_0.16.0_universal.app.tar.gz` | **macOS 13+ (archive `.app`)** — Archive directe de `Sambler.app` Universelle. |
| `Sambler_0.16.0_amd64.deb` | **Linux (Ubuntu / Debian / Mint / Pop!_OS)** — Paquet `.deb` incluant `sambler-setup-wayland`. |
| `Sambler-0.16.0-1.x86_64.rpm` | **Linux (Fedora / openSUSE / RHEL)** — Paquet `.rpm` avec dépendances runtime et `sambler-setup-wayland`. |
| `Sambler_0.16.0_amd64.AppImage` | **Linux (universel / portable)** — Binaire autonome sans installation. |
| `sambler-setup-wayland` | **Linux Wayland (optionnel)** — Utilitaire réversible (`enable` / `disable` / `status`) pour les utilisateurs AppImage voulant activer le collage automatique `evdev`+`uinput`. |
| `SHA256SUMS.txt` | Empreintes SHA-256 de tous les fichiers Windows, macOS et Linux. |

## Nouveautés de 0.16.0 / What's new in 0.16.0

- **Version macOS native complète (Apple Silicon & Intel, macOS 13 Ventura+)** :
  - **Binaire Universel (`.dmg` + `.app.tar.gz`)** avec Hardened Runtime (`--options runtime`) et intégration macOS soignée : feux tricolores natifs, menu natif localisé à chaud (`Édition` / `Fenêtre` / `⌘Q` / `⌘C`/`⌘V`/`⌘A`/`⌘Z`), réouverture au clic sur le Dock et langue système détectée via CoreFoundation.
  - **Raccourci global `Ctrl+Cmd` (`⌃⌘`)** (plus `Option droite`, `Cmd droite`, `⌥+Espace`, `Ctrl droite`) via `CGEventTap` en mode écoute par défaut + sonde anti-blocage en cas de révocation Accessibilité, annulation `Échap` sans jamais bloquer `Cmd+Option+Esc`, et abandon automatique sur les raccourcis système (`⌃⌘F`, `⌃⌘Q`, `⌃⌘Espace`) ou clics souris.
  - **Barre flottante `Grains Obsidienne` par-dessus les Spaces plein écran** (`CanJoinAllApplications` + `setCanHide(false)`), sans jamais voler le focus.
  - **Protection des mots de passe & presse-papiers privé** : double détection `IsSecureEventInputEnabled()` + `AXUIElement` (`AXSecureTextField`) + suivi Spotlight/Raycast, sauvegarde/restauration multi-types `NSPasteboard` bornée à 600 ms avec exclusion du Presse-papiers universel (`CurrentHostOnly`) et des gestionnaires de presse-papiers (`org.nspasteboard.TransientType` / `ConcealedType`), collage `⌘V` adapté à la disposition clavier (AZERTY/QWERTY/Dvorak/Bépo) et frappe Unicode.
  - **Audio CoreAudio, Trousseau & fichiers** : capture `cpal` avec veille chaude 20 s et pré-enregistrement 220 ms zéroïsé (désactivés sur Bluetooth, micros Continuity iPhone et périphériques agrégés), chiffrement local via le **Trousseau macOS** + ChaCha20-Poly1305 avec récupération guidée si la clé est absente/divergente, LaunchAgent `~/Library/LaunchAgents/org.sambler.app.plist`, transcription de fichiers WAV / Ogg Opus / MP3 / M4A / AAC / ALAC / FLAC (`symphonia`) avec sélecteur `NSOpenPanel` et anti-veille `IOKit`.
  - **Carte de permissions macOS** (Micro + Accessibilité) avec ouverture directe des Réglages Système et actualisation automatique au retour dans Sambler.
- **Améliorations transverses issues d'un audit complet sur Windows, Linux et macOS** :
  - **Budget d'ouverture micro** adapté aux boîtes de permission système (35 s) et aux réveils Bluetooth (8 s), et préservation intégrale des gros presse-papiers ou mots de passe non sauvegardables sur macOS et Linux.
  - **Windows** : re-spawn automatique du worker UIA après timeout pour ne jamais perdre la détection des mots de passe, lecture de l'état de verrouillage WTS dès le démarrage et sur reconnexion, arrêts WASAPI bornés sans attente sur le thread MTA, détection des forks VS Code (Kiro, Trae, Antigravity).
  - **Linux** : suivi de fenêtre compositeur sous sway/Hyprland, identification correcte des Flatpak (`xdg-dbus-proxy`), prise en charge de GNOME Console, GNOME/Elementary Terminal, Warp et COSMIC Terminal, restauration presse-papiers sérialisée entre deux dictées rapides, garde Bluetooth et `disarm_epoch` sur le standby, durcissement Secret Service (`LinuxProtector`), profil éphémère `0700` dans `$XDG_RUNTIME_DIR`, avertissement AT-SPI2 si le bus est absent, et correction `SIGPIPE` dans `sambler-setup-wayland` et `package-linux.sh`.
  - **Cœur partagé, texte & accessibilité** : normalisation de `settings.json` avant validation (évite la réinitialisation sur valeur hors borne) avec retry sur verrou antivirus, majuscules respectées après ordinaux et abréviations dans ~15 langues + `"IJ"` néerlandais + faux positifs `"new line"`, segment final silencieux >2 min non bloquant, « Pas d'historique pour la prochaine dictée » préservé si la prise est annulée/vide, restauration du focus clavier sur les cartes permissions/historique/palettes, et licences tierces (`symphonia-codec-alac`, `ring`) complétées.

## À savoir / Good to know

- **L'accès Rambler intégré est lisible dans le code et les fichiers de l'application.** Si Google le révoque ou le restreint, saisissez un autre accès dans Réglages › Accès à Rambler, sans réinstaller.
- **macOS (sans certificat Apple Developer)** : le `.dmg` est signé en ad-hoc avec Hardened Runtime. Au premier lancement, si Gatekeeper bloque l'ouverture (ou indique que l'application est « endommagée » sur Apple Silicon), utilisez *Réglages Système › Confidentialité et sécurité › Ouvrir quand même* ou exécutez `xattr -cr /Applications/Sambler.app`. Après une mise à jour, si Accessibilité ne répond plus, retirez Sambler avec `−` puis rajoutez-le avec `+`. Voir `docs/macos/README.md`.
- **Windows** : exécutables non signés (SmartScreen : « Informations complémentaires » → « Exécuter quand même » / *More info* → *Run anyway*). Vérifiez `SHA256SUMS.txt`.

Code source sous licence MIT ; Opus, Symphonia, ring, les polices et les autres composants tiers gardent leurs licences (`THIRD_PARTY_LICENSES.txt`).
