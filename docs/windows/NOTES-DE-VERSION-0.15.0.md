# Sambler 0.15.0 — Windows 10/11 & Linux (FR / EN)

**Dictez au curseur dans n'importe quelle application sur Windows 10, Windows 11 et Linux (X11 & Wayland), avec Rambler/Jetson de Google comme unique moteur.** Maintenez `Ctrl+Win` (Windows) ou `Ctrl+Super` (Linux), parlez, relâchez : le texte arrive d'un bloc là où vous écrivez.

**Dictate at your cursor in any app on Windows 10, Windows 11 and Linux (X11 & Wayland), powered by Google's Rambler/Jetson.** Hold `Ctrl+Win` (Windows) or `Ctrl+Super` (Linux), speak, release: your text lands right where you type.

## Fichiers de cette version / Release files

| Fichier / File | Plateforme / Usage |
| --- | --- |
| `Sambler-0.15.0-windows-x64-setup.exe` | **Windows 10 / 11 x64** — Installateur utilisateur sans droits administrateur / Per-user Windows installer, no admin rights required. |
| `Sambler-0.15.0-windows-x64-portable.zip` | **Windows 10 / 11 x64 (portable)** — Extraire et lancer `Sambler.exe` (`Data\`) / Extract and run `Sambler.exe` (settings stay in `Data\`). |
| `Sambler_0.15.0_amd64.deb` | **Linux (Ubuntu / Debian / Mint / Pop!_OS)** — Paquet `.deb` incluant `sambler-setup-wayland`. |
| `Sambler-0.15.0-1.x86_64.rpm` | **Linux (Fedora / openSUSE / RHEL)** — Paquet `.rpm` avec dépendances runtime et `sambler-setup-wayland`. |
| `Sambler_0.15.0_amd64.AppImage` | **Linux (universel / portable)** — Binaire autonome sans installation. |
| `sambler-setup-wayland` | **Linux Wayland (optionnel)** — Utilitaire réversible (`enable` / `disable` / `status`) pour les utilisateurs AppImage voulant activer le collage automatique `evdev`+`uinput`. |
| `SHA256SUMS.txt` | Empreintes SHA-256 de tous les fichiers Windows et Linux. |

## Nouveautés de 0.15.0 / What's new in 0.15.0

- **Version Linux complète (X11 & Wayland)** :
  - **X11 complet dès l'installation** : raccourcis globaux (Maintien / Bascule / Intelligent, `Ctrl+Super`, touche unique PTT, `Échap`), détection des apps et terminaux (`Ctrl+Shift+V` / `Shift+Insert` sur `xterm`/`urxvt`), protection AT-SPI2 des champs mot de passe, presse-papiers multi-MIME avec préservation des images/fichiers et collage automatique `XTest`.
  - **Wayland en deux modes au choix** : prêt à l'emploi sans permission spéciale (portail bureau `xdg-desktop-portal` + copie privée automatique « Copié — Ctrl+V »), ou **mode complet opt-in** via `sudo sambler-setup-wayland enable` (groupe dédié `sambler-input` + ACL clavier + `/dev/uinput`, 100 % réversible via `disable` ou désinstallation).
  - **Audio, sécurité & fichiers Linux** : capture `cpal` (PipeWire / PulseAudio / ALSA) avec pré-enregistrement 220 ms zéroïsé et veille chaude 20 s, chiffrement via le trousseau système **Secret Service** (GNOME Keyring / KWallet) + ChaCha20-Poly1305, détection verrouillage/veille `logind` + ScreenSaver, autostart `.desktop` compatible `$APPIMAGE`, et transcription de fichiers MP3 / M4A / AAC / ALAC / FLAC en pur Rust (`symphonia`) + sélecteur Portal.
- **Compatibilité Windows 10 durcie (zéro changement sur Windows 11)** :
  - WebView2 minimal garanti (`111.0.0.0`), support Windows N/KN sans Media Feature Pack (`/DELAYLOAD` sur `mfplat.dll` / `mfreadwrite.dll`), repli WASAPI `GetMixFormat`, noms des apps classiques Windows 10, bordure 1 px dédiée Windows 10 et `-webkit-mask` pour WebView2 111–119.
- **Fiabilité, sécurité & fluidité (Windows + Linux)** :
  - **Isolation ACL Tauri** : la barre flottante `overlay` ne peut appeler aucune commande applicative.
  - **Presse-papiers & clavier Windows** : vérification du PID lecteur dans `WM_RENDERFORMAT`, gestion propre du timeout `stage()` et des restaurations occupées, correction d'un interblocage PreRoll sur annulation, correction d'un arrêt Windows annulé qui laissait Sambler muet, et correction de la capsule native click-through.
  - **Moteur & transcription de fichiers** : vérification de connexion avant dictée (changement VPN/Wi-Fi), tampon micro porté à 12 s, reconnexion avec backoff et renvoi du segment interrompu en transcription de fichiers, silences gérés sans faux marqueur `[Passage non transcrit]`, support Ogg Opus tronqués/pages nil et WAV A-law/µ-law/float64/streamés.
  - **Texte & interface** : point conservé après guillemets/parenthèses fermants, règles personnelles protégeant URLs/emails/code, profil Fidèle sans consignes Rambler, correction des homographes FR/EN en mode `Auto`, relais niveau 60 Hz sans roundtrip thread UI, fondu `Grains Obsidienne` sans clignotement, contraste WCAG 1.4.11 sur `Verre et aurore`, et licences tierces embarquées dans tous les paquets.

## À savoir / Good to know

- **L'accès Rambler intégré est lisible dans le code et les fichiers de l'application.** Si Google le révoque ou le restreint, saisissez un autre accès dans Réglages › Accès à Rambler, sans réinstaller.
- **Windows** : exécutables non signés (SmartScreen : « Informations complémentaires » → « Exécuter quand même » / *More info* → *Run anyway*). Vérifiez `SHA256SUMS.txt`.

Code source sous licence MIT ; Opus, Symphonia, les polices et les autres composants tiers gardent leurs licences (`THIRD_PARTY_LICENSES.txt`).
