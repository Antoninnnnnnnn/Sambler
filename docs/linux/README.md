# Sambler pour Linux · Sambler for Linux

**FR** — Sambler permet de dicter au curseur dans l’application active avec Rambler/Jetson, sous **X11** comme sous **Wayland**, en paquets `.deb`, `.rpm` et `.AppImage`.  
**EN** — Sambler lets you dictate at the cursor in the active application using Rambler/Jetson on both **X11** and **Wayland**, distributed as `.deb`, `.rpm`, and `.AppImage` packages.

---

## 1. Environnements pris en charge · Supported environments

| Session | Comportement par défaut / Default behavior | Mode complet / Full mode |
|---|---|---|
| **X11** | **Complet immédiatement** : raccourcis globaux (maintien / bascule), suivi de la fenêtre active et insertion directe au curseur. Aucun réglage root requis. | Inclus par défaut / Built-in |
| **Wayland** | **Presse-papiers automatique (`clipboard-fallback`)** : fonctionne sans privilège root ; le texte dicté est placé dans le presse-papiers Wayland pour être collé (`Ctrl+V`). | **Opt-in réversible** via `sudo sambler-setup-wayland enable` : raccourcis globaux + insertion directe au curseur via `/dev/uinput`. |

---

## 2. Installation · Installing Sambler

### Debian / Ubuntu 24.04+ (`.deb`)

```bash
sudo apt install ./Sambler_*_amd64.deb
```

- Installe `/usr/bin/sambler-setup-wayland` et `/usr/share/doc/sambler/99-sambler-input.rules`, et recommande un trousseau Secret Service (`gnome-keyring | kwallet6 | kwallet5`).
- La désinstallation ou la purge du paquet (`sudo apt remove sambler` / `sudo apt purge sambler`) nettoie automatiquement les règles udev, le chargement `uinput`, les membres et le groupe `sambler-input`, et réinitialise `/dev/uinput` (`root:root 0600`).

### Fedora / RHEL / openSUSE (`.rpm`)

```bash
sudo dnf install ./Sambler-*.x86_64.rpm
```

- Installe `/usr/bin/sambler-setup-wayland` et la documentation dans `/usr/share/doc/sambler/`.
- La désinstallation complète (`sudo dnf remove sambler`, lorsque `$1 = 0`, sans toucher aux mises à niveau) exécute automatiquement le même nettoyage (`rpm-postrm.sh`).

### AppImage portable (`.AppImage`)

```bash
chmod +x Sambler_*_amd64.AppImage
./Sambler_*_amd64.AppImage
```

- Autonome sur la plupart des distributions Linux x86_64.
- Pour activer le mode Wayland complet avec l’AppImage, utilisez le script autonome `sambler-setup-wayland` fourni dans la release (ou `packaging/linux/sambler-setup-wayland` dans ce dépôt).

### Vérifier l’intégrité · Verify checksums

```bash
sha256sum -c SHA256SUMS-linux.txt
```

---

## 3. Mode Wayland complet (`sambler-setup-wayland`)

Vérifier l’état courant **sans root** / Check current status **without root**:

```bash
sambler-setup-wayland status
```

Activer le mode Wayland complet (raccourcis globaux + insertion directe) / Enable full Wayland mode:

```bash
sudo sambler-setup-wayland enable
# ou en précisant l'utilisateur / or specify username explicitly:
sudo sambler-setup-wayland enable <username>
```

Puis **fermez et rouvrez votre session une fois** pour appliquer le groupe `sambler-input`, et vérifiez que `Active Wayland mode` affiche `full` avec `sambler-setup-wayland status`.

Revenir à l’état initial à tout moment / Revert cleanly at any time:

```bash
sudo sambler-setup-wayland disable
```

---

## 4. Confidentialité et sécurité · Privacy & security model

- **Principe du moindre privilège et compromis clavier (`sambler-input`) / Least privilege & keyboard-read tradeoff**:
  - **FR** — La règle [`packaging/linux/99-sambler-input.rules`](../../packaging/linux/99-sambler-input.rules) n’ouvre **jamais** `/dev/uinput` en `0666`. Elle accorde `0660` sur `/dev/uinput` au groupe système dédié `sambler-input` et accorde la lecture seule aux claviers (`ENV{ID_INPUT_KEYBOARD}=="1"`) via ACL POSIX (`setfacl`, préservant le groupe `input` existant pour les autres outils, avec repli `0640` si `setfacl` est absent), sans ajouter l’utilisateur au groupe `input` (qui exposerait souris, pavés tactiles et manettes). **Compromis à connaître** : l’appartenance à `sambler-input` permet à **tout processus exécuté sous votre compte utilisateur** de lire les périphériques clavier (`/dev/input/event*` clavier, y compris les mots de passe saisis pendant la session) et d’injecter des frappes virtuelles via `/dev/uinput`. Si vous ne souhaitez pas accorder cette capacité, restez en mode presse-papiers par défaut (`clipboard-fallback`) ou révoquez l’accès à tout moment avec `sudo sambler-setup-wayland disable` (qui retire les règles, les ACL, tous les membres, le groupe `sambler-input` et réinitialise `/dev/uinput` en `root:root 0600`).
  - **EN** — [`packaging/linux/99-sambler-input.rules`](../../packaging/linux/99-sambler-input.rules) **never** opens `/dev/uinput` to `0666`. It grants `0660` on `/dev/uinput` to the dedicated `sambler-input` system group and grants read-only access exclusively to keyboards (`ENV{ID_INPUT_KEYBOARD}=="1"`) via POSIX ACL (`setfacl`, preserving the existing `input` group for other tools, with a `0640` group fallback if `setfacl` is unavailable), avoiding the broader `input` group (mice, touchpads, gamepads). **Security tradeoff**: membership in `sambler-input` allows **any process running under your user account** to read keyboard input devices (including passwords typed while logged in) and inject virtual keystrokes via `/dev/uinput`. If you prefer not to grant this capability, stay in the rootless `clipboard-fallback` mode or revoke access at any time with `sudo sambler-setup-wayland disable` (which removes the rules, ACLs, all members, the `sambler-input` group, and resets `/dev/uinput` to `root:root 0600`).
- **Trousseau système (Secret Service)** : les secrets et l’historique local optionnel s’appuient sur le trousseau de session Linux (`org.freedesktop.secrets`, ex. GNOME Keyring ou KWallet).
- **Protection des champs mot de passe (AT-SPI2) / Password-field detection (AT-SPI2)**:
  - **FR** — Sous Linux, Sambler détecte les champs de mot de passe via le bus d’accessibilité bureau **AT-SPI2** et dépend du fait que l’accessibilité soit active dans la session (`org.a11y.Status.IsEnabled`). Si AT-SPI2 est désactivé ou si une application n’expose pas le rôle mot de passe via AT-SPI2, la détection ne peut pas être garantie : évitez de déclencher une dictée lorsque le curseur est dans un champ sensible.
  - **EN** — On Linux, password-field detection uses the **AT-SPI2** desktop accessibility bus and depends on desktop accessibility being enabled (`org.a11y.Status.IsEnabled`). If AT-SPI2 is disabled or an application does not expose password roles over AT-SPI2, Sambler cannot reliably detect password fields — avoid triggering dictation while focused in sensitive inputs.
- **Aucun audio enregistré sur disque** : l’audio micro reste en mémoire vive uniquement ; l’historique local est désactivé par défaut.

---

## 5. Compiler et empaqueter localement · Building locally

### Dépendances système (Ubuntu 24.04 / Debian)

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libwebkit2gtk-4.1-dev \
  libgtk-3-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  libasound2-dev \
  patchelf \
  rpm \
  xdg-utils \
  libssl-dev \
  pkg-config \
  build-essential \
  cmake \
  file
```

Prérequis supplémentaires : **Rust** (`rustup`, toolchain stable) et **Node.js 24**.

### Construction des paquets `.deb`, `.rpm` et `.AppImage`

Le ciblage Linux passe par la surcharge [`app/src-tauri/tauri.linux.conf.json`](../../app/src-tauri/tauri.linux.conf.json), ce qui laisse `tauri.conf.json` (Windows) strictement intact :

```bash
bash app/scripts/package-linux.sh
```

Les paquets générés, `sambler-setup-wayland` et `SHA256SUMS-linux.txt` sont placés dans `dist-linux/`.

> **Environnements sans FUSE (Docker / CI)** : le script définit `APPIMAGE_EXTRACT_AND_RUN=1` par défaut afin que la génération `.AppImage` fonctionne sans `/dev/fuse`.
