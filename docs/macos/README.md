# Sambler pour macOS · Sambler for macOS

**FR** — Sambler permet de dicter au curseur dans l’application active avec Rambler/Jetson sur **macOS 13 Ventura ou ultérieur**, en binaire **Universel** natif pour **Apple Silicon (M1–M4)** et **Intel**.  
**EN** — Sambler lets you dictate at the cursor in the active application using Rambler/Jetson on **macOS 13 Ventura or later**, distributed as a native **Universal** binary for both **Apple Silicon (M1–M4)** and **Intel** Macs.

---

## 1. Configuration requise · System requirements

- **Système / OS** : macOS 13.0 Ventura ou ultérieur (*macOS 13.0 Ventura or later*).
- **Architectures** : Apple Silicon (`arm64` — M1, M2, M3, M4) **et** Intel (`x86_64`), réunis dans un seul paquet **Universal** (`.dmg` et `.app.tar.gz`).
- **Vérifier l’intégrité / Verify checksums** :

```bash
shasum -a 256 -c SHA256SUMS-macos.txt
```

---

## 2. Installation et premier lancement · Installation & first launch

1. Ouvrez `Sambler_<version>_universal.dmg`.
2. Glissez **Sambler.app** dans le dossier **Applications** (`/Applications`).
3. Éjectez l’image disque, puis lancez **Sambler** depuis `/Applications`.

### Premier lancement (build communautaire signé ad-hoc / Gatekeeper)

**FR** — Les versions distribuées actuellement sont signées **ad-hoc** (sans certificat payant Apple Developer ID ni notarisation Apple). Au premier lancement après téléchargement depuis Internet, macOS Gatekeeper peut bloquer l’ouverture :

- **Sur Apple Silicon (macOS 15 Sequoia / macOS 26)**, Gatekeeper peut afficher *« Sambler est endommagé et ne peut pas être ouvert »* sans proposer le bouton **Ouvrir quand même** (*Open Anyway*). La commande Terminal ci-dessous retire l’attribut de quarantaine sur l’application copiée dans `/Applications` et résout immédiatement ce blocage :

```bash
xattr -cr /Applications/Sambler.app
```

- **Méthode via Réglages Système (lorsque le bouton est proposé)** :
  1. Essayez d’ouvrir **Sambler** depuis `/Applications` et fermez la boîte de dialogue d’avertissement.
  2. Ouvrez **Réglages Système → Confidentialité et sécurité** (*System Settings → Privacy & Security*).
  3. Descendez jusqu’à la section **Sécurité** et cliquez sur **Ouvrir quand même** (*Open Anyway*), puis confirmez avec votre mot de passe ou Touch ID.

**EN** — Community builds are currently **ad-hoc signed** (not notarized with a paid Apple Developer ID). On first launch after downloading from the Internet, macOS Gatekeeper may block opening the app. On **Apple Silicon (macOS 15 / 26)**, Gatekeeper may even report *"Sambler is damaged and can't be opened"* without offering an **Open Anyway** button in System Settings; running `xattr -cr /Applications/Sambler.app` in Terminal clears the quarantine attribute and resolves this cleanly. When offered, you can also allow it via **System Settings → Privacy & Security → Open Anyway**.

---

## 3. Autorisations macOS · Permissions

Sambler applique le principe du moindre privilège : il ne demande ni la caméra, ni l’automatisation AppleEvents, et n’enregistre jamais d’audio sur disque.

| Autorisation / Permission | Réglages Système / System Settings | Rôle / Purpose |
|---|---|---|
| **Microphone** *(requis / required)* | **Confidentialité et sécurité → Micro** (*Privacy & Security → Microphone*) | Capture votre voix pendant une dictée active, pendant le test du micro, et pendant la veille rapide optionnelle de 20 s ou le pré-tampon mémoire de 300 ms (désactivé automatiquement en Bluetooth ; en mémoire vive uniquement, jamais enregistré sur disque). |
| **Accessibilité** *(recommandé / recommended)* | **Confidentialité et sécurité → Accessibilité** (*Privacy & Security → Accessibility*) | Active les raccourcis globaux (`CGEventTap`), le suivi du champ actif (`AXUIElement`) et l’insertion directe au curseur. |

### Ce qui fonctionne avec ou sans Accessibilité · Behavior with and without Accessibility

- **Sans Accessibilité / Without Accessibility** :
  - Vous pouvez dicter depuis l’interface de Sambler ou l’icône de la barre de menus ; le texte dicté reste disponible dans Sambler et/ou copié dans le presse-papiers pour être collé manuellement (`⌘V`).
  - **Protection des champs mot de passe déjà active** : macOS expose l’état système `IsSecureEventInputEnabled` même sans autorisation Accessibilité, ce qui permet à Sambler de refuser l’insertion dans les champs sécurisés natifs (mots de passe, déverrouillage, Terminal en mode *Secure Keyboard Entry*).
- **Avec Accessibilité / With Accessibility** :
  - Raccourcis globaux fiables dans toutes les applications (maintien, bascule ou mode intelligent).
  - Suivi de l’application et du champ de saisie actif (`AXUIElement`), incluant la détection fine des champs `AXSecureTextField`.
  - Insertion directe au curseur (collage automatique avec sauvegarde/restauration du presse-papiers ou frappe directe selon vos réglages).

### Mise à jour ad-hoc et Accessibilité · Re-granting Accessibility after an ad-hoc update

- **FR** — Parce que les builds communautaires sont signés ad-hoc, macOS peut conserver une ancienne empreinte dans **Accessibilité** après une mise à jour, même si **Sambler** apparaît encore coché dans la liste. Si les raccourcis globaux ou le collage automatique ne répondent plus après une mise à jour, sélectionnez **Sambler** dans **Réglages Système → Confidentialité et sécurité → Accessibilité**, supprimez-le avec **`−`**, puis ajoutez `/Applications/Sambler.app` à nouveau avec **`+`** et cliquez sur **Vérifier à nouveau** dans Sambler.
- **EN** — Because community builds are ad-hoc signed, macOS may keep a stale code-signature entry in **Accessibility** after an update even if **Sambler** still looks checked in the list. If global shortcuts or automatic pasting stop working after updating, select **Sambler** in **System Settings → Privacy & Security → Accessibility**, remove it with **`−`**, add `/Applications/Sambler.app` back with **`+`**, and click **Check again** in Sambler.

---

## 4. Raccourcis clavier · Keyboard shortcuts

- **Raccourci par défaut / Default shortcut** : **`Ctrl+Cmd` (`⌃⌘`)** (maintien par défaut ; configurable en *Maintien*, *Bascule* ou *Intelligent*).
- **Autres raccourcis pratiques / Convenient alternatives** :
  - Touche dédiée simple : **`Option droite`** (`RightOption`, *Right Option*), **`Cmd droite`** (`RightCmd`, *Right Cmd*), **`Ctrl droite`** (`RightCtrl`, *Right Ctrl*), ou **`F13`–`F20`**…
  - Combinaison classique : **`Option+Espace`** (`Alt+Space`, *Option+Space*), **`⌃+⇧+<lettre>`**, etc.
- **Annulation intelligente d’accord (*chord-abort*)** :
  - **FR** — Lorsque vous maintenez `⌃⌘` et appuyez immédiatement sur une autre touche (par exemple **`⌃⌘F`** pour le plein écran ou **`⌃⌘Q`** pour verrouiller la session), Sambler annule automatiquement la dictée afin de ne jamais interférer avec les raccourcis système de macOS.
  - **EN** — Pressing another key while holding `⌃⌘` (such as **`⌃⌘F`** for fullscreen or **`⌃⌘Q`** to lock the screen) automatically aborts dictation so macOS shortcuts keep working seamlessly.
- **Annuler une prise en cours / Cancel active take** : touche **`Échap` (`Esc`)** (activée par défaut).

---

## 5. Confidentialité et Trousseau macOS · Privacy & Keychain

- **Aucun audio sur disque / No audio on disk** : le micro n’est ouvert que pour la dictée active, le test du micro et, selon votre réglage de réactivité, la veille rapide optionnelle de 20 s après dictée ou le pré-tampon en mémoire vive de 300 ms (automatiquement désactivé en Bluetooth et effacé à l’arrêt ou au verrouillage) ; aucun audio n’est jamais écrit sur disque, et l’historique local est désactivé par défaut.
- **Trousseau macOS (*Keychain*)** : les données sensibles (consentement, accès Rambler mémorisé, lexique et expressions personnels, historique et notes du Carnet) sont chiffrées à l’aide d’une clé protégée dans le Trousseau de votre session (service **`org.sambler.app`**, compte **`master-key`**).
- **Note sur les mises à jour ad-hoc / Note on ad-hoc updates** :
  - **FR** — Parce que les builds communautaires sont signés ad-hoc (sans identité Developer ID fixe d’une version à l’autre), le remplacement de `/Applications/Sambler.app` lors d’une mise à jour peut amener macOS à redemander l’accès au Trousseau (**Toujours autoriser**).
    - **Trousseau verrouillé ou accès refusé** : si votre Trousseau de session est verrouillé ou si vous avez cliqué sur *Refuser*, Sambler ne réinitialise pas vos données chiffrées — déverrouillez votre Trousseau, relancez Sambler et choisissez **Toujours autoriser** (*Always Allow*) à l’invite macOS.
    - **Clé absente ou incohérente (récupération guidée)** : si la clé du Trousseau a été supprimée ou ne correspond plus aux fichiers chiffrés existants, Sambler affiche au lancement une boîte de dialogue de récupération guidée qui archive les anciens fichiers chiffrés sous le suffixe `.unreadable-*` et crée une nouvelle clé fonctionnelle au lieu de rester bloqué en lecture seule (vos réglages généraux `settings.json` restent intacts).
    - **Avertissement** : ne supprimez l’entrée du Trousseau qu’en dernier recours — supprimer cette clé rend **illisibles** votre historique chiffré, vos notes du Carnet et vos règles personnelles (dictionnaire et raccourcis vocaux) existants.
    - Pour réinitialiser manuellement l’entrée du Trousseau si nécessaire : `security delete-generic-password -s "org.sambler.app" -a "master-key"` puis relancez Sambler.
  - **EN** — Because community builds are ad-hoc signed without a stable Developer ID across releases, replacing `/Applications/Sambler.app` on update may prompt macOS Keychain for confirmation (*Always Allow*).
    - **Locked Keychain or denied access**: if your login Keychain is locked or you clicked *Deny*, Sambler does not reset your encrypted data — unlock your Keychain, relaunch Sambler, and choose **Always Allow** when macOS prompts.
    - **Missing or mismatched key (guided recovery)**: if the Keychain key was deleted or no longer matches existing encrypted files, Sambler displays a guided recovery dialog on launch that archives old encrypted files as `.unreadable-*` and creates a fresh key instead of getting stuck read-only. Ordinary settings in `settings.json` are preserved.
    - **Warning**: deleting the Keychain key makes existing encrypted dictation history, Notebook notes, and personal rules (dictionary and voice shortcuts) **unreadable** — only remove it as a last resort.
    - To remove the old Keychain entry manually if needed: `security delete-generic-password -s "org.sambler.app" -a "master-key"`, then relaunch Sambler.

---

## 6. Désinstallation complète · Complete uninstall

1. Quittez **Sambler** depuis son icône dans la barre de menus.
2. Exécutez les commandes suivantes dans **Terminal** pour retirer l’application, ses données locales, son agent de démarrage (`LaunchAgent`) et son entrée du Trousseau :

```bash
# 1. Supprimer l'application / Remove the application
rm -rf /Applications/Sambler.app

# 2. Supprimer les réglages, données locales et caches WebKit / Remove settings, local data, and caches
rm -rf "$HOME/Library/Application Support/org.sambler.app" \
       "$HOME/Library/WebKit/org.sambler.app" \
       "$HOME/Library/Caches/org.sambler.app"

# 3. Retirer le démarrage à l'ouverture de session (si activé) / Remove LaunchAgent (if enabled)
launchctl bootout "gui/$(id -u)" "$HOME/Library/LaunchAgents/org.sambler.app.plist" 2>/dev/null || true
rm -f "$HOME/Library/LaunchAgents/org.sambler.app.plist"

# 4. Supprimer l'entrée du Trousseau macOS / Remove macOS Keychain entry
security delete-generic-password -s "org.sambler.app" -a "master-key" 2>/dev/null || true
```

3. *(Optionnel)* Vous pouvez également retirer **Sambler** des listes **Micro** et **Accessibilité** dans **Réglages Système → Confidentialité et sécurité** (et vérifier l’absence d’entrée `org.sambler.app` dans l’app **Trousseau d’accès**).

---

## 7. Compiler et empaqueter localement · Building locally

### Prérequis · Prerequisites

- **macOS 13+** avec **Xcode Command Line Tools** (`xcode-select --install`).
- **CMake** (`brew install cmake`) — requis pour compiler la bibliothèque `libopus` intégrée (*required to build bundled `libopus`*).
- **Rust** (`rustup`, toolchain `stable`) avec les deux cibles macOS :

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

- **Node.js 24**.

### Construction du `.dmg` Universel et de l’archive `.app.tar.gz`

Le ciblage macOS passe par la surcharge [`app/src-tauri/tauri.macos.conf.json`](../../app/src-tauri/tauri.macos.conf.json), qui laisse `tauri.conf.json` (Windows) intact :

```bash
bash app/scripts/package-macos.sh
```

Les fichiers générés sont placés dans `dist-macos/` :
- `Sambler_<version>_universal.dmg`
- `Sambler_<version>_universal.app.tar.gz`
- `SHA256SUMS-macos.txt`

> **Signature Developer ID (optionnelle)** : `tauri.macos.conf.json` laisse `"signingIdentity": null` afin que les builds locaux et CI fonctionnent sans certificat payant (avec signature ad-hoc automatique via `package-macos.sh`). Pour signer avec un certificat Apple Developer ID installé dans votre Trousseau, définissez `APPLE_SIGNING_IDENTITY="Developer ID Application: …"` avant d’exécuter le script.
