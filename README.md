<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://anchor.creativegeek.net/assets/brand/anchor-emerald-mark-on-dark.svg">
    <img src="https://anchor.creativegeek.net/assets/brand/anchor-emerald-mark-on-light.svg" width="104" alt="Anchor">
  </picture>
</p>

<h1 align="center">Anchor Download Manager</h1>

<p align="center"><strong>Downloads that keep going.</strong><br>
The familiar desktop download manager workflow. A native Windows and Linux app without a browser engine.</p>

<p align="center">
  <a href="https://github.com/Creative-Geek/Anchor-Download-Manager/blob/main/LICENSE"><img src="https://img.shields.io/badge/licence-GPL--3.0--or--later-blue.svg" alt="Licence: GPL-3.0-or-later"></a>
  <a href="https://github.com/Creative-Geek/Anchor-Download-Manager/releases/latest"><img src="https://img.shields.io/github/v/release/Creative-Geek/Anchor-Download-Manager?include_prereleases&label=public%20beta" alt="Latest public beta release"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078d4.svg" alt="Windows 10 and 11, 64-bit">
  <img src="https://img.shields.io/badge/Linux-x86__64-0078d4.svg" alt="Linux x86_64">
</p>

<p align="center"><sub>Windows 10 and 11, 64-bit, and Linux x86_64. No account, no ads. No Electron or webview.</sub></p>

<p align="center">
  <a href="https://anchor.creativegeek.net/"><img src="https://anchor.creativegeek.net/assets/shots/main-window-live.webp" width="880" alt="Anchor's main window with eight downloads in a table: one 2.2 GB video at 20.19 percent, three more in progress, and four complete."></a>
</p>

<p align="center"><sub>Screenshots from the current Windows build. Names and addresses are demo data.</sub></p>

## Why Anchor

A download server may allow one connection but refuse the next. That should mean a slower download,
not a failed one. Anchor starts the transfer on one connection, adds connections progressively when
the server supports separate parts, and backs off to the connections the server allows.

The goal is not the most connections. It is the finished file, without tuning settings for each link.

The workflow is a main download list, a name and folder to confirm, and a separate window for each
transfer.

### When a download gets difficult

| Situation | What Anchor does |
|---|---|
| The server refuses extra connections | It reduces them instead of treating the server's limit as a reason to give up. |
| A link that works only once | The browser handoff keeps the download stream open while you confirm the save location. |
| An interrupted download | Saved progress stays on disk; when the server supports resume, Anchor continues from it. |
| An expired address | Refresh the address for the same file; Anchor checks it before resuming with the saved progress. |

### The everyday controls

| Control | What it does |
|---|---|
| Pause and resume | Saved bytes stay on disk, so a resumable download continues instead of starting over. |
| The browser handoff | Capture a download from the browser, or paste the address when the extension is off. |
| The transfer window | The file map fills as parts are written, each connection shows whether it is receiving, waiting or reconnecting, and a graph shows the last seconds of speed. |
| Resume support, shown | Shown for this download, not assumed. Some servers allow it; others need a fresh start or address. |
| Finished means the whole file | Work in progress stays separate; the final name appears only after every part has arrived and been saved to disk. |
| Categories | Video, Music, Documents, Programs, Compressed and Other, in the main list. |
| Queue | Downloads beyond the concurrent limit wait in the queue and start when a slot frees. |
| Speed limit | A global cap, for when the line is needed for a call, a game or a stream. |
| Close to the tray | Close the main window without stopping downloads, and bring it back from the tray. |

| Confirm the file | Follow the transfer | Finish |
|---|---|---|
| <img src="https://anchor.creativegeek.net/assets/shots/download-file-info.webp" width="260" alt="The Download File Info dialog: address, Video category, save folder and size."> | <img src="https://anchor.creativegeek.net/assets/shots/download-window.webp" width="260" alt="The per-download window: status, size and rate above a segment map, then connection rows and a speed graph."> | <img src="https://anchor.creativegeek.net/assets/shots/download-complete.webp" width="260" alt="The Download complete dialog with Open, Open with, Open folder and Close."> |
| The name, folder and category, right where you expect them. | Saved progress, live connections and the speed graph. | The only dialog you get at the end. |

100+ automated download checks cover these situations alongside normal downloads and compare the
saved file's contents where applicable, not just whether a progress bar reaches 100%.

### A native app

The interface is Qt 6 Widgets on a Rust engine: no Chromium runtime and no webview, so the download
manager does not carry a browser of its own.

## Status

Public beta source, version 0.2.8. The core download flows are built and tested; the Windows
and Linux apps, installers, browser handoff and beta updater ship together.
[The website](https://anchor.creativegeek.net/) carries the Windows installer and the Linux tarball.
macOS packaging is not part of this release.

## What is in the repository

- `crates/anchor-core` — the download engine: jobs, segmentation, checkpointing, persistence, HTTP,
  limits, resume and refresh.
- `crates/anchor-host` — the background process. It owns the engine and serves the local IPC
  endpoint; it is also the browser's native messaging host.
- `crates/anchor-proto` — the IPC and native-messaging message types and framing.
- `crates/anchor-cli` — a headless command-line driver for the engine.
- `crates/anchor-testkit` — the deterministic test server and fixtures.
- `qt-app` — the Qt 6 Widgets front end.
- `extension` — the Chromium MV3 extension (Chrome, Brave, Helium, Edge).
- `scripts` — packaging, installer, legal notices and the quick-start guide.
- `guide` — the public assets for the installed quick-start guide.
- `PROTOCOL.md` — the local IPC and native-messaging protocol.

## Build

Requirements:

- Windows 10/11 x64, or Linux x86_64 (glibc 2.35 or newer).
- Rust 1.89 or later (the toolchain file pins the version).
- Qt 6.8.3 or later, including the Qt CMake package. The release workflow uses Qt 6.8.3 LTS;
  on Windows use MSVC 2022 x64, and on Linux use a `linux_gcc_64` build.
- CMake 3.21 or later and Visual Studio 2022 or Ninja on Windows; Ninja and a C++20 compiler on
  Linux.
- Inno Setup 7 for the Windows installer (not needed for a plain build or the Linux package).
- Node.js and pnpm for the extension tests.

Build the host and the CLI:

```powershell
cargo build --release -p anchor-host
cargo build --release -p anchor-cli
```

Build the Qt app:

```powershell
Set-Location qt-app
cmake --preset msvc-release -DCMAKE_PREFIX_PATH="C:\Qt\6.12.0\msvc2022_64"
cmake --build --preset msvc-release
```

Build the distributable folder and installer:

```powershell
$env:ANCHOR_QT_PREFIX = "C:\Qt\6.12.0\msvc2022_64"
pwsh scripts/package.ps1 -Installer
```

The result is `dist\anchor` (the app and its runtime) and `dist\AnchorSetup-<version>.exe`. Change
`ANCHOR_QT_PREFIX` if Qt is installed elsewhere; `package.ps1` passes it to CMake and falls back to
`cmake` on `PATH`.

On Linux, package the host, the Qt app, the runtime and the quick-start guide into a tarball:

```bash
ANCHOR_QT_PREFIX="$HOME/Qt/6.8.3/gcc_64" ANCHOR_QT_JOBS=2 bash scripts/package-linux.sh
```

The result is `dist/linux/anchor-<version>-linux-x86_64.tar.gz`. Extract it and run `./install.sh`;
the installer is per-user, needs no sudo, installs into `~/.local/lib/anchor`, creates the
`~/.local/bin/anchor` launcher, desktop entry and icon, and registers the browser host.

## Run

The packaged layout puts `anchor.exe` and `anchor-host.exe` in the same folder; the app starts the
host when it needs it. For a build tree, point the app at the host explicitly:

```powershell
$env:ANCHOR_HOST_EXE = "$PWD\target\debug\anchor-host.exe"
.\qt-app\build\msvc-debug\Debug\anchor.exe
```

The host stores its database, token and logs under `%LOCALAPPDATA%\anchor` on Windows and
`~/.anchor` on Linux by default. The CLI accepts `--data-dir` and works without the GUI.

## Tests

```powershell
cargo test -p anchor-core --lib
cargo test -p anchor-core --test m1_download --test m2_persistence --test m2_resume
cargo test --workspace
```

The full workspace suite is intentionally expensive; run it before a release. The Qt suite:

```powershell
Set-Location qt-app
ctest --preset msvc-debug
```

The extension tests:

```powershell
Set-Location extension
pnpm test
```

## Browser extension

Load `extension/` unpacked from `chrome://extensions` (or `brave://extensions`,
`edge://extensions`) with Developer mode on. For Firefox, copy `manifest.firefox.json` to
`manifest.json` in a staging folder and load it from `about:debugging#/runtime/this-firefox`.

The extension claims a download only after the host accepts the handoff; otherwise the browser
keeps it.

## Updates

Anchor checks a signed beta update note once a day and from **Help → Check for updates**. The
request carries only the application version; no id and no telemetry. The note names the version
and an HTTPS package for each platform (the Windows installer and the Linux tarball) with its size
and SHA-256. The app verifies the note's RSA signature and the package hash before offering
**Update now**; it never installs without that click. Active downloads pause, the package installs
over the old version, and Anchor reopens with the downloads resuming from their checkpoints. On
Linux the update replaces the app in `~/.local/lib/anchor` while keeping the extension folder path
and the data in `~/.anchor`.

The beta is not Authenticode-signed, so Windows may warn on the first install; the site explains
the SmartScreen step. The update note's signing key is offline and is not part of this repository.
There is no stable channel and no automatic downgrade; a withdrawn build is marked in the note.

The browser extension is loaded unpacked and cannot update itself. When an old extension sends a
handoff, the app offers the reload instructions once per session; the guide has the same step. The
installed Linux package places the Chromium extension in `~/.local/lib/anchor/anchor-extension` and
the Firefox manifest folder in `~/.local/lib/anchor/anchor-extension-firefox`.

## Licence

Anchor is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License as published by the Free Software Foundation, either version 3 of the
License, or (at your option) any later version. See `LICENSE`.

The application bundles or links third-party components under their own licences; see
`scripts/legal/THIRD-PARTY-NOTICES.md` and `scripts/legal/LGPL-3.0.txt`. Qt is used under the
LGPLv3, dynamically linked.

## Contributing

Issues and pull requests are welcome. This public repository is a snapshot of the source; the
maintainer reviews and integrates changes into the next snapshot. By contributing you agree that
your contribution is licensed under GPL-3.0-or-later.

## Privacy

Anchor performs no telemetry. It stores download state and logs locally; the update check, when
enabled, sends only the application version and channel. Security reports should go through
GitHub's private vulnerability reporting rather than a public issue.
