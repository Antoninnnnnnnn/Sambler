# Sambler

**Voice dictation for Windows and Linux.** Hold a shortcut, speak, let go: your
text appears where you were typing, in any application (Word, Notepad, Chrome,
Edge, Brave, Firefox, VS Code…). Speech recognition runs on Google's
Rambler/Jetson service. The interface is available in **French and English**
(follows your system language by default, switchable live in Settings).

**[Website](https://antoninnnnnnnn.github.io/Sambler/)**
· **[Download the latest version](https://github.com/Antoninnnnnnnn/Sambler/releases/latest)**
· Free and open source ([MIT](LICENSE.md))

## Download and install

### Windows 10 / 11 (x64)

| File | Use it for |
| --- | --- |
| `Sambler-…-windows-x64-setup.exe` | Installing Sambler for your Windows account (~4.5 MB). No administrator rights needed. |
| `Sambler-…-windows-x64-portable.zip` | Running Sambler without installing it: extract the `Sambler` folder and open `Sambler.exe`. Its settings stay in the `Data\` folder next to it. |

You need Windows 10 (1809+) or Windows 11 x64 (with Microsoft Edge WebView2
Runtime, built into Windows 11) and an Internet connection. No account or setup
is required: Sambler includes built-in access to the speech service.

The Windows files are not code-signed yet, so SmartScreen may warn you. Click
« Informations complémentaires » / « More info », then « Exécuter quand même » /
« Run anyway ». You can verify each download against `SHA256SUMS.txt` attached
to the release.

To update, run the new installer. It replaces the previous version in place,
keeps your settings, and closes Sambler if it is running.

### Linux (x86_64 — X11 & Wayland)

| File | Use it for |
| --- | --- |
| `Sambler_…_amd64.deb` | Debian / Ubuntu 24.04+ (`sudo apt install ./Sambler_*_amd64.deb`). |
| `Sambler-….x86_64.rpm` | Fedora / RHEL / openSUSE (`sudo dnf install ./Sambler-*.x86_64.rpm`). |
| `Sambler_…_amd64.AppImage` | Portable AppImage for most Linux x86_64 distributions. |

On **X11**, global shortcuts and direct cursor insertion work immediately with
no root setup. On **Wayland**, Sambler starts rootless in automatic-copy mode
(`Ctrl+V`) and includes a reversible least-privilege helper
(`sudo sambler-setup-wayland enable`) to unlock Hold-to-speak and direct cursor
insertion. See the **[Linux guide](docs/linux/README.md)** for full details.
Verify downloads against `SHA256SUMS-linux.txt`.

## How to use it

1. **First launch**: Sambler explains what is sent to Google, asks you to turn
   on dictation (nothing is sent before that), lets you pick and test your
   microphone, and guides you through a first test sentence where you can
   already customize your shortcut and gesture.
2. **Dictate anywhere**: click in a text field, hold **Ctrl+Win**, speak,
   then let go. The text is inserted at the cursor.
   During onboarding or in « Réglages », you can change the shortcut (including
   2-key chords like **Ctrl+Win** or **Alt+Space**, classic combos like
   **Ctrl+Shift+F2**, or single push-to-talk keys like **Right Ctrl**,
   **Right Alt**, **Caps Lock**, or **F13–F24**) and pick how it behaves:
   - **Hold** (« Maintenir »): hold while speaking, release to finish.
   - **Toggle** (« Bascule »): press once to start, press again to stop.
   - **Smart** (« Intelligent »): hold to talk, or tap briefly for hands-free
     mode and press again to stop.
3. **Cancel** at any time with **Escape** while speaking — nothing is inserted.
4. **Never lose text**: if the field changed or does not accept direct
   insertion, your text is kept in **Recents** (« Récents ») inside Sambler,
   ready to copy. You can also choose to insert wherever the cursor is when you
   finish, or always keep dictations in Sambler. Password fields and secure
   desktops are refused outright: no audio is sent, and if a password field
   takes focus during dictation, the microphone is cut immediately.

You can also dictate directly inside the Sambler window (« Dicter dans
Sambler »), without using a shortcut.

## What it does

- **Quick start, clean audio**: captures with Windows speech processing by
  default (noise suppression, beamforming and auto-gain for laptop mics), with a
  **Raw** mode for USB/XLR studio microphones, and encodes in 48 kbps Opus. To
  avoid clipping your first words, the mic stays quietly warm for 20 seconds
  after a dictation — with optional 300 ms in-RAM pre-roll for wired mics, or
  strict on-demand opening.
- **Instant, clean insertion**: pastes in one block and restores your previous
  clipboard (excluded from Win+V history and cloud clipboard sync), writes
  directly in Word, Notepad and WordPad, or types character by character if you
  never want the clipboard touched. Password fields are always refused (no audio
  sent, never inserted into).
- **All Rambler languages**: defaults to French (with non-breaking spaces and
  `« »` quotation marks, while keeping common English tech terms intact), with
  an automatic French/English mode plus all languages supported by Rambler —
  English, German, Spanish, Italian, Portuguese, Russian, Arabic, Japanese,
  Korean, Hindi and regional Indian languages (Bengali, Gujarati, Kannada,
  Malayalam, Marathi, Punjabi, Tamil, Telugu, Urdu), as well as Chinese, Dutch,
  Polish, Turkish, Ukrainian, and more via Rambler's multilingual mode.
- **Your vocabulary and your style**: automatic punctuation and capitalization,
  spoken layout commands in **French and English** (« à la ligne », « nouveau
  paragraphe », « ouvrez les guillemets » / “new line”, “new paragraph”,
  “open quote”…), a personal dictionary that also guides speech recognition so
  names and jargon come out right, voice shortcuts, and custom formatting
  instructions (« Consignes Rambler ») globally or per application.
- **Discreet floating bar**: a small matte-black capsule that reacts smoothly to
  your voice, flashes a brief green check when text is inserted, and never
  steals focus from the window you are typing in. Place it bottom-center,
  top-center, or near the cursor, with optional start/stop sounds.
- **Notebook** (« Carnet »): dictated notes and transcription of audio files
  (WAV, Ogg Opus, MP3, M4A/AAC, FLAC — plus WMA on Windows — up to 2 hours).
- **Recents, optional history, and activity**: recent dictations kept briefly in
  memory, an optional encrypted history, activity stats (words per day, streaks,
  words per app), and three window themes (« Doux et rond » by default, plus
  « Verre et aurore » and « Obsidienne ») in light, dark, or system mode, each
  with ready-made presets and customizable 3-color palettes (color wheel and
  saved palettes).

## Privacy

- **What goes to Google**: your voice audio **only while you dictate** (and only
  after you turn dictation on), any audio files you explicitly choose to
  transcribe in the Notebook (« Carnet »), your chosen language, and — if you
  configure them — your personal dictionary words and custom formatting
  instructions. No audio is ever saved to disk by Sambler.
- **Microphone behavior**: no audio is transmitted while idle (an idle
  connection keep-alive may stay open without sending audio). By default, the
  microphone stays warm for 20 seconds after a dictation and closes completely
  afterwards. The optional short 300 ms in-memory pre-roll buffer (capturing up
  to ~220 ms before key press on wired mics) pauses automatically on Bluetooth
  and is cleared on exit and when Windows locks. You can also switch to
  on-demand capture.
- **What stays on your PC**: application names, window titles, document contents,
  your clipboard, and microphone level tests never leave your machine.
- **Recents and history**: Recents live in memory only (1, 5, or 10 minutes) and
  are wiped when your session locks or Sambler exits. History is off by default;
  when enabled, it is encrypted for your Windows account (DPAPI) or stored via
  your Linux system keyring (Secret Service + ChaCha20-Poly1305).
- **Clipboard**: text copied or pasted by Sambler is excluded from Windows
  clipboard history (Win+V) and cloud sync, and marked sensitive on Linux
  clipboard managers that support `x-kde-passwordManagerHint`.
- **Local storage**: `%LOCALAPPDATA%\org.sambler.app` on installed Windows,
  `Data\` next to `Sambler.exe` in Windows portable mode, or
  `$XDG_DATA_HOME/org.sambler.app` (`~/.local/share/org.sambler.app`) on Linux.

**About the built-in access.** The access credentials for the speech service are
included in the application and in this repository, so anyone can read them. If
Google revokes or limits them, dictation stops for everyone; you can enter
another access in Réglages › Accès à Rambler without reinstalling. `RAMBLER_*`
environment variables take precedence over the built-in access.

## Known limitations

- Right after switching to Brave, its text field may not expose itself to
  Windows accessibility in time; the text is kept in Recents instead. Starting
  Brave with `--force-renderer-accessibility` avoids this.
- Outlook (classic and new) has not been thoroughly tested yet.
- On long dictations, the speech service sometimes inserts `*` bullet formatting
  on its own, which Sambler keeps as is.
- The desktop app supports Windows 10/11 x64 and Linux x86_64 (X11 & Wayland).
  The Rust engine also builds on macOS, Android and iOS (see below).

Release notes for each version are in [docs/windows](docs/windows/) (in French).

## Build from source

You need Rust (1.90 or later), Node 24, a C/C++ toolchain, and CMake (plus
GTK 3 / WebKitGTK 4.1 development headers on Linux — see
[docs/linux/README.md](docs/linux/README.md)). From the `app/` folder:

| To | Run |
| --- | --- |
| Start in development mode (Windows) | `powershell -ExecutionPolicy Bypass -File scripts\dev.ps1` |
| Check the interface | `npm ci`, `npm run typecheck`, `npm test`, `npm run build` |
| Run the native tests | `cd src-tauri`, then `cargo test --locked` |
| Build Windows installer + portable ZIP | `powershell -ExecutionPolicy Bypass -File scripts\package.ps1` (output in `dist-windows/`) |
| Build Linux `.deb`, `.rpm`, `.AppImage` | `bash scripts/package-linux.sh` (output in `dist-linux/`) |

More in the [application guide](app/README.md), the
[Linux guide](docs/linux/README.md), and the
[Windows design dossier](docs/windows/README.md) (in French).

## What is in this repository

| Folder | Contents |
| --- | --- |
| [`app/`](app/README.md) | The desktop application (Windows & Linux): Tauri 2, with a Rust host (`app/src-tauri/`) and a bilingual FR/EN React/TypeScript interface (`app/src/`). |
| `crates/` | The Rust dictation engine and SDK (`rambler-engine`, `rambler-audio`, `rambler-transport`, `rambler-protocol`) and the `rambler` command-line tool. |
| `packaging/linux/` | Linux Wayland opt-in helper (`sambler-setup-wayland`), udev rules, and `.deb`/`.rpm` post-removal scripts. |
| [`site/`](site/) | The static project website (HTML, CSS, vanilla JS). |
| `src/rambler/` | The Python 0.3 reference implementation. |
| [`docs/`](docs/) | Linux guide, Windows design dossier, protocol research, test evidence, status and roadmap. |

Developers who want to use the engine directly (SDK, command line, Python):
see **[the engine and SDK guide](docs/engine.md)**.

## Credits

Sambler started from **[PixelBoard](https://github.com/Akshayykadam/PixelBoard)**,
an independent Android keyboard by Akshayykadam that uses Rambler for voice
typing. Sambler's engine, and the way it talks to the Rambler/Jetson service,
were rebuilt from PixelBoard 1.3.4, then compared with PixelBoard 1.3.5.
Thank you for that work.

Sambler also relies on [Tauri](https://tauri.app/), [React](https://react.dev/),
the [Opus codec](https://opus-codec.org/), and the Figtree, Fraunces, Geist
Mono, Hanken Grotesk, Mona Sans and DM Mono fonts (via Fontsource), each under
its own license.

Sambler is not affiliated with Google or with PixelBoard.

## License

Sambler's own code and documentation are under the [MIT License](LICENSE.md).
Third-party components keep their own licenses and notices, listed in
[THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) and the
[audio dependency notices](crates/rambler-audio/THIRD_PARTY_LICENSES). Access
to the hosted Rambler/Jetson service is governed separately.

To contribute, see [CONTRIBUTING](CONTRIBUTING.md). Apart from the built-in
service access, keep keys, tokens, personal audio, raw captures, APK files and
decompiled sources out of the repository.
