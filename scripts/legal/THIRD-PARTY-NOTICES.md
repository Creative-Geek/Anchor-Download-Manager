# Third-party notices

Anchor Download Manager is free software under the GNU General Public License, version 3 or later
(GPL-3.0-or-later); see `LICENSE` and <https://github.com/Creative-Geek/Anchor-Download-Manager>. It includes or
links the following third-party components. Their licenses apply to those components.

## Qt 6

Anchor uses Qt 6 (6.12.0 on the Windows beta build), dynamically linked, under the GNU Lesser
General Public License, version 3 (LGPLv3). Qt is Copyright (C) The Qt Company Ltd. and its
contributors.

The Qt libraries (including the plugins deployed beside `anchor.exe`) are shipped as unmodified
DLLs in the application folder. You may replace them with a compatible build of Qt; Anchor loads
whatever Qt DLLs sit next to it and does not need to be recompiled to use a modified Qt. The full
LGPLv3 text ships in `LGPL-3.0.txt` next to this file and is shown in Anchor's About window.

The corresponding source for the Qt version shipped here is published by The Qt Company at
<https://download.qt.io/official_releases/qt/> and <https://code.qt.io/>. If you need the exact
source of the Qt build shipped here, ask through the project's issue tracker at
<https://github.com/Creative-Geek/Anchor-Download-Manager/issues> and it will be provided.

## Phosphor Icons

The interface uses Phosphor Icons, Copyright (c) 2023 Phosphor Icons, under the MIT License.
<https://phosphoricons.com>

## Microsoft Visual C++ runtime

`anchor.exe` and the Qt libraries need the Microsoft Visual C++ runtime. The app-local DLLs
(`msvcp140*.dll`, `vcruntime140*.dll`, `concrt140.dll`, `vccorlib140.dll`) are redistributed
under the Microsoft Visual Studio license terms for redistributable files. They are unmodified.

## Rust dependencies

The engine, host and command-line tools are written in Rust. Their third-party dependencies are
licensed under MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib and Unicode-3.0 terms, as
enforced by `cargo deny` (no GPL or AGPL). The exact versions are recorded in `Cargo.lock`; the
corresponding license texts are available from each crate's repository.

## Fonts

The installed application uses the Windows system font and bundles no font. The landing page
uses IBM Plex under the SIL Open Font License 1.1; it is not part of the installed application.

## Browser extensions

The Chrome and Firefox extensions are Anchor's own code and bundle no third-party libraries. The
browser they run in is covered by the browser's own license.

If you believe a component is missing from this notice, report it through the alpha feedback
channel before redistributing anything.
