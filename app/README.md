# Sambler Desktop (Windows, Linux & macOS): application guide

This folder contains the Sambler desktop application for **Windows 10/11 x64**,
**Linux x86_64 (X11 & Wayland)**, and **macOS 13+ Universal (Apple Silicon &
Intel)**. For what it does and how to install it, see the
[main README](../README.md), the [Linux guide](../docs/linux/README.md), and
the [macOS guide](../docs/macos/README.md). This guide is for building and
changing it.

The application uses the Rust dictation engine in `crates/` (see the
[engine and SDK guide](../docs/engine.md)). Its initial Windows product and
engineering dossier, in French, starts at [docs/windows](../docs/windows/README.md),
with the [application architecture](../docs/windows/07-architecture-application.md)
and the [packaging guide](../docs/windows/09-distribution-et-version-portable.md).

## Sambler Desktop (this directory)

Tauri 2 host in Rust (`src-tauri/`, standalone Cargo workspace, SDK crates
linked by path) with a bilingual French/English React/TypeScript interface
(`src/`). Rambler/Jetson is the only speech engine; the shipped binary contains
no simulated recognizer.

| Need | Command (from `app/`) |
| --- | --- |
| Run in development (Windows) | `powershell -ExecutionPolicy Bypass -File scripts\dev.ps1` (loads `RAMBLER_*` from the repository's local `.env` into that process only) |
| Run in development (Linux) | `npm run tauri dev` |
| Run in development (macOS) | `npm run tauri dev -- --config src-tauri/tauri.macos.conf.json` |
| Interface checks | `npm ci`, `npm run typecheck`, `npm test`, `npm run build` |
| Native tests (offline) | `cd src-tauri` then `cargo test --locked` |
| Windows installer + portable ZIP + SHA-256 | `powershell -ExecutionPolicy Bypass -File scripts\package.ps1` → `../dist-windows/` |
| Linux `.deb`, `.rpm`, `.AppImage` + SHA-256 | `bash scripts/package-linux.sh` → `../dist-linux/` |
| macOS Universal `.dmg` + `.app.tar.gz` + SHA-256 | `bash scripts/package-macos.sh` → `../dist-macos/` |

Prerequisites: Rust (1.90+), Node 24, a native C/C++ compiler, and CMake for the
bundled Opus build (see [BUILDING](../crates/rambler-audio/BUILDING.md)); on
Linux, also GTK 3, WebKitGTK 4.1, ALSA, and AppIndicator dev headers (see
[docs/linux/README.md](../docs/linux/README.md)); on macOS, Xcode Command Line
Tools, `cmake`, and both `aarch64-apple-darwin` & `x86_64-apple-darwin` Rust
targets (see [docs/macos/README.md](../docs/macos/README.md)). End users need
Windows 10/11 x64 (with WebView2 Evergreen), a Linux x86_64 desktop, or
macOS 13+ (Apple Silicon or Intel).

The Windows installer comes from `src-tauri/nsis/installer.nsi`, Tauri 2.12.6's
NSIS template with changes marked `Sambler:` (an older version is replaced in
place without prompting for a new directory, a running Sambler is closed without
asking, the language is always saved). When upgrading the Tauri CLI, start again
from its new template and re-apply them.

Sambler ships with built-in access to Rambler so a first launch works without
manual setup, defaulting both the interface and dictation language to French or
English matching the system locale (with default shortcut `Ctrl+Win` on Windows,
`Ctrl+Super` on Linux, `Ctrl+Cmd` on macOS; function shortcuts support `F13–F24`
on Windows/Linux and `F13–F20` on macOS). You can override credentials via
`RAMBLER_*` environment variables (and optionally `RAMBLER_AUTHORITY`, otherwise
the SDK default) or in Réglages › Accès à Rambler / Settings › Rambler access.
When replaced in the app, the installed edition remembers values with DPAPI on
Windows, Secret Service + ChaCha20-Poly1305 on Linux, or macOS Keychain +
ChaCha20-Poly1305 on macOS (local data in `~/Library/Application Support/org.sambler.app`);
the Windows portable edition keeps them in memory only.

Module map (`src-tauri/src/`): `controller/` (take state machine, single
Tokio task), `rambler/` (SDK adapter, capture handoff, watchdog), `text/`
(Natural/Faithful rendering, EN+FR voice commands, lexicon, expressions),
`transcribe/` (audio file decoding via Media Foundation on Windows and Symphonia
on Linux and macOS, plus direct Ogg Opus), `platform/windows/` (WASAPI capture,
UI Automation target, insertion, private clipboard, DPAPI, session events),
`platform/linux/` (CPAL/ALSA capture, X11 + Wayland/evdev/uinput keyboard &
insertion, AT-SPI2 password detection when available, Secret Service +
ChaCha20-Poly1305, logind session events), `platform/macos/` (CoreAudio/CPAL
capture, CGEventTap global shortcuts, AXUIElement + IsSecureEventInputEnabled
target & password detection, paste/typing insertion, NSPasteboard private
markers, Keychain + ChaCha20-Poly1305, LaunchAgent, sleep/lock notifications),
`storage/` and `history/` (data root, settings, protected rules, encrypted
SQLite history), `shell/` (Tauri commands, overlay window, tray, Windows native
capsule fallback). Shared contracts: `model.rs`, `ports.rs`, `ipc.rs` (mirrored
in `src/ipc/contract.ts`), `settings.rs`.

Acceptance harnesses (not part of the app; they call the real service and
drive a fresh Notepad window):

```text
cd src-tauri
cargo run --example recette_bloc_notes -- <wav> <fr|en> <hold|toggle|switch|cancel|all> [mic]
cargo run --example recette_app -- <wav> <hold|toggle|toggle-escape|silence|switch>
```

`recette_bloc_notes` drives the real controller with a WAV as microphone (or
the real microphone with `mic`, playing the WAV on the speakers);
`recette_app` presses the real global shortcut against a running Sambler.
Offline platform harnesses: `target_harness`, `notepad_harness`, `mic_probe`.

Start with one project in `app/` if the platforms share an interface. A single
project can produce builds for multiple operating systems. If you develop
independent interfaces, create a subdirectory under `app/` for each project and
declare the shared Rust crates as dependencies.

## Test the engine

Install [Rust, CMake, and a native compiler](../crates/rambler-audio/BUILDING.md).
From the repository root, run this test with a generated audio file and a
simulated server on your machine.

```sh
cargo fetch --locked
cargo test --locked --offline -p rambler-cli --features audio --example minimal_app
```

## Connect your application

An application can also share the SDK workspace. If its `Cargo.toml` is in
`app/`, add `app` to `members` in the root `Cargo.toml` and specify these
dependencies.

```toml
[dependencies]
rambler-engine = { path = "../crates/rambler-engine" }
rambler-transport = { path = "../crates/rambler-transport" }
rambler-audio = { path = "../crates/rambler-audio" }
bytes.workspace = true
tokio.workspace = true
```

With this shared-workspace layout, a manifest one level deeper uses paths
starting with `../../crates/`. Add its directory to the workspace members.

For a standalone SDK exercise, follow **Start → Finish → Show text → Copy**
with a WAV file as in the [Rust example](../crates/rambler-cli/examples/minimal_app.rs).
For the Windows product's first milestone, feed the microphone directly.
The application supplies signed 16-bit mono PCM
at 16 or 48 kHz, and the engine encodes it as Opus. Close the audio source
when the user finishes dictating. Handle cancellation, errors, and live
previews separately as described in the [SDK guide](../docs/research/sdk-integration-guide.md).

## What GitHub checks

| Platform | Engine checks |
| --- | --- |
| Windows, Linux, and macOS | Offline Rust tests and a CLI build with Opus. macOS coverage includes Intel and Apple Silicon. |
| Android | ARM64 engine build with Opus and a 16 KiB alignment check on the example binary. See [Android integration](../crates/rambler-transport/ANDROID_TLS.md). |
| iOS | iPhone build and local tests on an Apple Silicon simulator, including rejection of an untrusted certificate. |

Test microphone capture, interruptions, and insertion into another application
on physical devices (see the acceptance harnesses above). See also the
[Rust workflow](../.github/workflows/rust.yml).
