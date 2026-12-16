#!/usr/bin/env bash
#
# Assembles the Linux release tarball: the Qt frontend and the host daemon side by side, with the
# Qt runtime bundled, so a machine that has neither Qt nor the development toolchain can run it.
#
# The layout is per-user and fixed (`~/.local/lib/anchor`) because the browser handoff registers
# the host's absolute path. An AppImage mounts at a different path on every run, so the manifest
# would go stale; a tarball with an installer keeps the path stable.
#
# Usage:
#   scripts/package-linux.sh [--skip-build]
#
# Environment overrides:
#   ANCHOR_QT_PREFIX   Qt 6.8 prefix (default: ~/Qt/6.8.3/gcc_64)
#   ANCHOR_QT_JOBS     build parallelism (default: 2)
#   ANCHOR_OUT_DIR     output directory (default: <repo>/dist/linux)
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="${ANCHOR_ARCH:-x86_64}"
QT_PREFIX="${ANCHOR_QT_PREFIX:-$HOME/Qt/6.8.3/gcc_64}"
BUILD_DIR="${ANCHOR_BUILD_DIR:-$ROOT/qt-app/build/linux-release}"
OUT_DIR="${ANCHOR_OUT_DIR:-$ROOT/dist/linux}"
JOBS="${ANCHOR_QT_JOBS:-2}"

# The workspace version is the one version for the app, host, installer, guide and package name
# (ADR-0147); it is read from Cargo.toml instead of a second literal that can drift.
VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$ROOT/Cargo.toml" \
    | sed -n 's/^[[:space:]]*version[[:space:]]*=[[:space:]]*"\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)".*/\1/p' \
    | head -n 1)"
if [ -z "$VERSION" ]; then
    echo "cannot read the workspace version from Cargo.toml" >&2
    exit 1
fi
for manifest in manifest.json manifest.firefox.json; do
    if ! grep -q '"version"[[:space:]]*:[[:space:]]*"'"$VERSION"'"' "$ROOT/extension/$manifest"; then
        echo "extension/$manifest does not carry version $VERSION" >&2
        exit 1
    fi
done

PACKAGE="anchor-$VERSION-linux-$ARCH"
STAGE="$OUT_DIR/$PACKAGE"

SKIP_BUILD=0
for arg in "$@"; do
    case "$arg" in
        --skip-build) SKIP_BUILD=1 ;;
        -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
        *) echo "unknown argument: $arg" >&2; exit 2 ;;
    esac
done

step() { printf '\n== %s\n' "$*"; }
require() {
    if [ ! -e "$1" ]; then
        echo "missing: $1" >&2
        exit 1
    fi
}

require "$QT_PREFIX/lib"
require "$QT_PREFIX/plugins"
require "$ROOT/qt-app/assets/brand/anchor-emerald-icon-dark.svg"

CARGO_BIN="${CARGO:-$(command -v cargo || true)}"
if [ -z "$CARGO_BIN" ]; then
    CARGO_BIN="$HOME/.cargo/bin/cargo"
fi
require "$CARGO_BIN"

if [ "$SKIP_BUILD" -eq 0 ]; then
    step "Building the host (release)"
    (cd "$ROOT" && "$CARGO_BIN" build --release -p anchor-host)

    step "Building the Qt frontend (release)"
    cmake -S "$ROOT/qt-app" -B "$BUILD_DIR" -G Ninja \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_PREFIX_PATH="$QT_PREFIX" \
        -DBUILD_TESTING=ON
    cmake --build "$BUILD_DIR" --parallel "$JOBS"

    step "Running the Qt tests"
    ctest --test-dir "$BUILD_DIR" --output-on-failure
fi

require "$BUILD_DIR/anchor"
require "$ROOT/target/release/anchor-host"

step "Assembling $PACKAGE"
rm -rf "$STAGE"
mkdir -p "$STAGE"/lib "$STAGE"/plugins \
    "$STAGE"/guide "$STAGE"/anchor-extension "$STAGE"/anchor-extension-firefox \
    "$STAGE"/share/applications \
    "$STAGE"/share/icons/hicolor/scalable/apps

cp "$BUILD_DIR/anchor" "$STAGE/anchor-bin"
cp "$ROOT/target/release/anchor-host" "$STAGE/anchor-host"

# The Qt runtime, trimmed to what `anchor` and the plugins we ship actually link. `ldd` reports
# the SONAME symlink; copy both the link and its real file so the loader finds the target.
copy_qt_deps() {
    local libs lib real
    libs=$(LD_LIBRARY_PATH="$QT_PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        ldd "$1" 2>/dev/null | awk '{print $3}' | grep "^$QT_PREFIX/lib/" | sort -u || true)
    while IFS= read -r lib; do
        [ -n "$lib" ] || continue
        real=$(readlink -f "$lib" 2>/dev/null || true)
        if [ -n "$real" ] && [ -e "$real" ]; then
            cp -a "$real" "$STAGE/lib/"
        fi
        if [ -e "$lib" ]; then
            cp -a "$lib" "$STAGE/lib/"
        fi
    done <<< "$libs"
}

copy_qt_deps "$BUILD_DIR/anchor"

# Only the plugin families the widget app uses: the platform plugins (xcb, plus the Wayland
# plugins when this Qt build supplies them), SVG/image formats, the SVG icon engine, TLS,
# network information, input methods, xcb GL integrations and accessibility.
for dir in platforms imageformats iconengines networkinformation tls \
           platforminputcontexts xcbglintegrations accessible \
           wayland-decoration-client wayland-graphics-integration-client \
           wayland-shell-integration; do
    plugin_dir="$QT_PREFIX/plugins/$dir"
    [ -d "$plugin_dir" ] || continue
    mkdir -p "$STAGE/plugins/$dir"
    for plugin in "$plugin_dir"/*.so; do
        [ -e "$plugin" ] || continue
        cp -a "$plugin" "$STAGE/plugins/$dir/"
        copy_qt_deps "$plugin"
    done
done

# The Qt 6.5+ xcb plugin loads libxcb-cursor; it is the one dependency a minimal desktop can miss.
for lib in /usr/lib/x86_64-linux-gnu/libxcb-cursor.so.0; do
    if [ -e "$lib" ]; then
        cp -a "$lib" "$STAGE"/lib/
    fi
done

cp "$ROOT/qt-app/assets/brand/anchor-emerald-icon-dark.svg" \
    "$STAGE/share/icons/hicolor/scalable/apps/anchor.svg"

# The pre-extracted Chromium and Firefox extensions and the quick-start page. The installer
# replaces the path placeholders with the installed folders, so the paths the user copies are
# always the real ones. Firefox requires the manifest file to be named manifest.json.
for file in manifest.json background.js content.js popup.html popup.js; do
    cp "$ROOT/extension/$file" "$STAGE/anchor-extension/$file"
done
cp -a "$ROOT/extension/src" "$STAGE/anchor-extension/"
cp -a "$ROOT/extension/icons" "$STAGE/anchor-extension/"
cp "$ROOT/extension/manifest.firefox.json" "$STAGE/anchor-extension-firefox/manifest.json"
for file in background.js content.js popup.html popup.js; do
    cp "$ROOT/extension/$file" "$STAGE/anchor-extension-firefox/$file"
done
cp -a "$ROOT/extension/src" "$STAGE/anchor-extension-firefox/"
cp -a "$ROOT/extension/icons" "$STAGE/anchor-extension-firefox/"
cp "$ROOT/scripts/quickstart-linux.html" "$STAGE/guide/index.html"

cat > "$STAGE/anchor" <<'WRAPPER'
#!/bin/sh
set -e
self=$(readlink -f "$0")
here=$(dirname "$self")
export LD_LIBRARY_PATH="$here/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export QT_PLUGIN_PATH="$here/plugins"
exec "$here/anchor-bin" "$@"
WRAPPER

cat > "$STAGE/share/applications/anchor.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Anchor Download Manager
Comment=Download manager
Exec=__ANCHOR_EXEC__
Icon=anchor
Terminal=false
Categories=Network;FileTransfer;
StartupWMClass=anchor-bin
DESKTOP

cat > "$STAGE/install.sh" <<'INSTALL'
#!/bin/sh
set -e
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
target="$HOME/.local/lib/anchor"
extension="$target/anchor-extension"
firefox_extension="$target/anchor-extension-firefox"
guide="$target/guide/index.html"

# List the processes installed at `target`, as "pid app" or "pid host". Only the executable path
# under `target` counts; a development build or another user's copy is left alone.
running_installed() {
    for proc in /proc/[0-9]*; do
        pid=${proc#/proc/}
        [ "$pid" = "$$" ] && continue
        [ -r "$proc/comm" ] || continue
        comm=
        IFS= read -r comm < "$proc/comm" || continue
        case "$comm" in
            anchor-bin|anchor-host) ;;
            *) continue ;;
        esac
        current=$(readlink -f "$proc/exe" 2>/dev/null || true)
        if [ "$current" = "$target_real/anchor-bin" ]; then
            printf '%s app\n' "$pid"
        elif [ "$current" = "$target_real/anchor-host" ]; then
            printf '%s host\n' "$pid"
        fi
    done
}

# Stop installed copies before replacing their files. Closing the app closes the host's stdin
# lifeline, so the host stops itself after checkpointing; a process that outlives the grace period
# is killed.
stop_installed() {
    [ -d "$target" ] || return 0
    target_real=$(CDPATH= cd -- "$target" && pwd -P)
    list=$(running_installed)
    had_app=0
    while read -r pid kind; do
        [ -n "$pid" ] || continue
        if [ "$kind" = "app" ]; then
            had_app=1
            kill -TERM "$pid" 2>/dev/null || true
        fi
    done <<EOF
$list
EOF

    i=0
    while [ "$i" -lt 50 ]; do
        list=$(running_installed)
        alive=0
        while read -r pid kind; do
            [ "$kind" = "app" ] && alive=1
        done <<EOF
$list
EOF
        [ "$alive" -eq 0 ] && break
        sleep 0.1
        i=$((i + 1))
    done

    limit=100
    i=0
    while [ "$i" -lt "$limit" ]; do
        list=$(running_installed)
        busy=0
        while read -r pid kind; do
            [ "$kind" = "host" ] && busy=1
        done <<EOF
$list
EOF
        [ "$busy" -eq 0 ] && break
        sleep 0.1
        i=$((i + 1))
    done

    list=$(running_installed)
    while read -r pid kind; do
        [ -n "$pid" ] || continue
        kill -KILL "$pid" 2>/dev/null || true
    done <<EOF
$list
EOF
}

stop_installed

mkdir -p "$HOME/.local/bin" \
         "$HOME/.local/share/applications" \
         "$HOME/.local/share/icons/hicolor/scalable/apps"

# Refresh the payload in place. The browser extension folders keep their path and directory
# across updates (Chrome tracks the loaded unpacked folder), so only their contents are copied
# over; all other top-level entries are replaced with the new version.
same_dir=0
if [ -d "$target" ]; then
    here_real=$(CDPATH= cd -- "$here" && pwd -P)
    target_real=$(CDPATH= cd -- "$target" && pwd -P)
    if [ "$here_real" = "$target_real" ]; then
        same_dir=1
    fi
fi
if [ "$same_dir" -eq 0 ]; then
    mkdir -p "$target"
    for entry in "$here"/* "$here"/.[!.]* "$here"/..?*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        base=${entry##*/}
        case "$base" in
            .|..) continue ;;
            anchor-extension|anchor-extension-firefox)
                mkdir -p "$target/$base"
                cp -a "$entry/." "$target/$base/" ;;
            *)
                rm -rf "$target/$base"
                cp -a "$entry" "$target/$base" ;;
        esac
    done
fi

chmod +x "$target/anchor" "$target/anchor-bin" "$target/anchor-host" \
         "$target/install.sh" "$target/uninstall.sh"

# The guide must name the installed folders, wherever the user's home is.
if [ -f "$guide" ]; then
    escaped=$(printf '%s' "$extension" | sed -e 's/[&|\\]/\\&/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g')
    sed -i "s|__ANCHOR_EXTENSION_PATH__|$escaped|g" "$guide"
    escaped_firefox=$(printf '%s' "$firefox_extension" | sed -e 's/[&|\\]/\\&/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g')
    sed -i "s|__ANCHOR_FIREFOX_EXTENSION_PATH__|$escaped_firefox|g" "$guide"
fi

# Register the native messaging host now, the way the Windows installer does. Settings remains
# the fallback if a browser directory could not be written.
if [ -x "$target/anchor-host" ]; then
    if ! "$target/anchor-host" --register-nm >/dev/null 2>&1; then
        printf '%s\n' "Browser integration could not be registered automatically."
        printf '%s\n' "Open Anchor -> Settings -> General to register it."
    fi
fi

ln -sfn "$target/anchor" "$HOME/.local/bin/anchor"
cp "$target/share/icons/hicolor/scalable/apps/anchor.svg" \
   "$HOME/.local/share/icons/hicolor/scalable/apps/anchor.svg"

# The desktop entry needs an absolute Exec path: `%h` is not a Desktop Entry field code. The
# packaged template carries a placeholder so the path is written here, at install time.
desktop="$target/share/applications/anchor.desktop"
if [ -f "$desktop" ]; then
    exec_path=$(printf '%s' "$target/anchor" | sed -e 's/[\\`"$]/\\&/g' -e 's/%/%%/g')
    case "$target/anchor" in
        *[[:space:]]*) exec_value="\"$exec_path\"" ;;
        *) exec_value="$exec_path" ;;
    esac
    exec_escaped=$(printf '%s' "$exec_value" | sed -e 's/[&|\\]/\\&/g')
    sed -i "s|__ANCHOR_EXEC__|$exec_escaped|g" "$desktop"
    cp "$desktop" "$HOME/.local/share/applications/anchor.desktop"
    chmod +x "$HOME/.local/share/applications/anchor.desktop"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" || true
fi

printf '%s\n' "Anchor installed in $target."
printf '%s\n' "Run: anchor   (or $HOME/.local/bin/anchor)"
printf '%s\n' "Chromium extension folder: $extension"
printf '%s\n' "Firefox extension folder: $firefox_extension"
printf '%s\n' "Quick-start guide: $guide"

if [ "${ANCHOR_NO_OPEN:-0}" != "1" ] && [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    if command -v xdg-open >/dev/null 2>&1; then
        xdg-open "$guide" >/dev/null 2>&1 &
    elif command -v gio >/dev/null 2>&1; then
        gio open "$guide" >/dev/null 2>&1 &
    else
        printf '%s\n' "Open this guide in your browser: $guide"
    fi
else
    printf '%s\n' "Open this guide in your browser: $guide"
fi

if [ "${ANCHOR_NO_LAUNCH:-0}" != "1" ] && [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    nohup "$target/anchor" >/dev/null 2>&1 &
fi
INSTALL

cat > "$STAGE/uninstall.sh" <<'UNINSTALL'
#!/bin/sh
set -e
rm -rf "$HOME/.local/lib/anchor"
rm -f "$HOME/.local/bin/anchor"
rm -f "$HOME/.local/share/applications/anchor.desktop"
rm -f "$HOME/.local/share/icons/hicolor/scalable/apps/anchor.svg"
rm -f "$HOME/.config/google-chrome/NativeMessagingHosts/com.anchor.host.json"
rm -f "$HOME/.config/BraveSoftware/Brave-Browser/NativeMessagingHosts/com.anchor.host.json"
rm -f "$HOME/.config/chromium/NativeMessagingHosts/com.anchor.host.json"
rm -f "$HOME/.mozilla/native-messaging-hosts/com.anchor.host.json"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" || true
fi

printf '%s\n' "Anchor removed. Your jobs and downloads in ~/.anchor are kept."
UNINSTALL

cat > "$STAGE/README.txt" <<'README'
Anchor Download Manager __ANCHOR_VERSION__ (Linux __ANCHOR_ARCH__)
================================================================

Install
-------
  tar -xzf anchor-__ANCHOR_VERSION__-linux-__ANCHOR_ARCH__.tar.gz
  cd anchor-__ANCHOR_VERSION__-linux-__ANCHOR_ARCH__
  ./install.sh

The installer is per-user and needs no sudo. It puts the app in
~/.local/lib/anchor, creates the anchor launcher in ~/.local/bin, adds the
desktop entry and icon, registers the browser host, and opens the quick-start
guide.

Run
---
  anchor
  # or ~/.local/bin/anchor
  # or Anchor Download Manager from your launcher

Browser handoff
---------------
The quick-start guide names the installed extension folders:
  ~/.local/lib/anchor/anchor-extension           (Chromium)
  ~/.local/lib/anchor/anchor-extension-firefox   (Firefox)

Chromium: open chrome://extensions (Brave: brave://extensions, Chromium:
chromium://extensions), turn on Developer mode, click Load unpacked, and choose
the anchor-extension folder.

Firefox: open about:debugging#/runtime/this-firefox, click Load Temporary
Add-on, and choose manifest.json in the anchor-extension-firefox folder. Firefox
keeps a temporary add-on only until it restarts; load it again after a restart.

Chrome, Brave, Chromium, Helium and Firefox are supported. A Flatpak or Snap
browser may not see the host; use the distribution's normal package if the
handoff fails.

If the host registration failed, open Settings -> General and click Register
Native Messaging Manifest.

Requirements
------------
- glibc 2.35 or newer (Ubuntu 22.04 / Zorin 17 or newer).
- A desktop with X11 or XWayland; the Wayland platform plugin is bundled when
  the build's Qt provides it.
- Chrome, Brave, Chromium, Helium or Firefox for the browser handoff.

Updating
--------
Help -> Check for updates downloads the signed Linux package, replaces the app
in ~/.local/lib/anchor, and reopens it. You can also extract a newer tarball
and run ./install.sh over the old install; the extension folder keeps its path
and the app's jobs and downloads stay in place.

Data
----
Jobs, logs and the authentication token live in ~/.anchor. Downloads go to
the folder you choose in the app.

Uninstall
---------
  ~/.local/lib/anchor/uninstall.sh

The uninstaller removes the app, launcher, desktop entry and native
messaging manifests; it leaves ~/.anchor and your downloads alone.
README

sed -i "s|__ANCHOR_VERSION__|$VERSION|g; s|__ANCHOR_ARCH__|$ARCH|g" \
    "$STAGE/guide/index.html" "$STAGE/README.txt"

chmod +x "$STAGE/anchor" "$STAGE/anchor-bin" "$STAGE/anchor-host" \
         "$STAGE/install.sh" "$STAGE/uninstall.sh"

step "Packing"
tar -C "$OUT_DIR" -czf "$OUT_DIR/$PACKAGE.tar.gz" "$PACKAGE"
( cd "$OUT_DIR" && sha256sum "$PACKAGE.tar.gz" > "$PACKAGE.tar.gz.sha256" )

printf '\n%s\n' "Package: $OUT_DIR/$PACKAGE.tar.gz"
printf '%s\n' "Checksum: $OUT_DIR/$PACKAGE.tar.gz.sha256"
printf '%s\n' "Install: tar -xzf $PACKAGE.tar.gz && cd $PACKAGE && ./install.sh"
