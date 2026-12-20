#!/usr/bin/env bash
#
# Assembles the macOS release app: a real `Anchor.app` containing the Qt frontend, the host daemon
# beside it and the Qt runtime deployed into the bundle, so a Mac without Qt can run it.
#
# The bundle exists because it is what the browser handoff points at: a stable
# `…/Anchor.app/Contents/MacOS/anchor-host` path that survives updates, which the loose build
# binary never had. Both binaries are ad-hoc signed (free, no Apple account); Gatekeeper still asks
# the first time, and the user opens the app once (docs/shipping.md, decision 3).
#
# Usage:
#   scripts/package-mac.sh [--skip-build]
#
# Environment overrides:
#   ANCHOR_QT_PREFIX   Qt 6 prefix (default: ~/Qt/6.8.3/macos)
#   ANCHOR_QT_JOBS     build parallelism (default: 2)
#   ANCHOR_BUILD_TYPE  CMake build type (default: Release)
#
# The host is a plain cargo release build, so its architecture follows the machine or the
# `--target` the caller sets. On Apple Silicon that is arm64; an Intel build needs a separate run.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
QT_PREFIX="${ANCHOR_QT_PREFIX:-$HOME/Qt/6.8.3/macos}"
BUILD_TYPE="${ANCHOR_BUILD_TYPE:-Release}"
BUILD_DIR="${ANCHOR_BUILD_DIR:-$ROOT/qt-app/build/macos-$BUILD_TYPE}"
OUT_DIR="${ANCHOR_OUT_DIR:-$ROOT/dist/mac}"
JOBS="${ANCHOR_QT_JOBS:-2}"

if [ "$(uname -s)" != "Darwin" ]; then
    echo "this script packages a macOS app and must run on macOS (found $(uname -s))" >&2
    exit 1
fi

# The workspace version is the one version for the app, host, bundle and package name (ADR-0147).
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

SKIP_BUILD=0
for arg in "$@"; do
    case "$arg" in
        --skip-build) SKIP_BUILD=1 ;;
        -h|--help) sed -n '2,24p' "$0"; exit 0 ;;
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
require "$QT_PREFIX/bin/macdeployqt"
require "$ROOT/qt-app/Info.plist.in"
require "$ROOT/qt-app/assets/brand/anchor.icns"

CARGO_BIN="${CARGO:-$(command -v cargo || true)}"
if [ -z "$CARGO_BIN" ]; then
    CARGO_BIN="$HOME/.cargo/bin/cargo"
fi
require "$CARGO_BIN"

if [ "$SKIP_BUILD" -eq 0 ]; then
    step "Building the host (release)"
    (cd "$ROOT" && "$CARGO_BIN" build --release -p anchor-host)

    step "Building the Qt frontend (release bundle)"
    cmake -S "$ROOT/qt-app" -B "$BUILD_DIR" \
        -DCMAKE_BUILD_TYPE="$BUILD_TYPE" \
        -DCMAKE_PREFIX_PATH="$QT_PREFIX" \
        -DBUILD_TESTING=OFF
    cmake --build "$BUILD_DIR" --parallel "$JOBS"
fi

# The host half is always required; in the --skip-build path the release job has just built it.
require "$ROOT/target/release/anchor-host"

BUNDLE="$BUILD_DIR/anchor.app"
if [ ! -d "$BUNDLE" ]; then
    BUNDLE="$BUILD_DIR/$BUILD_TYPE/anchor.app"
fi
if [ ! -d "$BUNDLE" ]; then
    BUNDLE="$BUILD_DIR/Anchor.app"
fi
require "$BUNDLE/Contents/MacOS/anchor"

# CMake names the bundle after the target (`anchor.app`). What a user sees in the Dock and
# Finder, and what the browser manifest points at, is the display name.
DISPLAY_BUNDLE="$BUILD_DIR/Anchor.app"
if [ "$BUNDLE" != "$DISPLAY_BUNDLE" ]; then
    rm -rf "$DISPLAY_BUNDLE"
    mv "$BUNDLE" "$DISPLAY_BUNDLE"
    BUNDLE="$DISPLAY_BUNDLE"
fi

step "Deploying the Qt runtime into the bundle"
# macdeployqt copies the frameworks and plugins the app needs, and writes the portable install
# names into the binaries. Without it the app only runs on a machine that has Qt.
"$QT_PREFIX/bin/macdeployqt" "$BUNDLE" -always-overwrite

step "Placing the host inside the bundle"
# Beside the app executable, which is exactly where the app looks for it and where the native
# messaging manifest can name it durably.
cp "$ROOT/target/release/anchor-host" "$BUNDLE/Contents/MacOS/anchor-host"
chmod +x "$BUNDLE/Contents/MacOS/anchor-host"

# macdeployqt's own signing runs before the host is copied in, so both binaries are signed here:
# the host first, then the bundle (nested code must be signed before its container).
step "Signing (ad-hoc)"
codesign --force --sign - "$BUNDLE/Contents/MacOS/anchor-host"
codesign --force --sign - "$BUNDLE"
codesign --verify --deep --strict --verbose=2 "$BUNDLE"

step "Verifying the bundle"
test -x "$BUNDLE/Contents/MacOS/anchor"
test -x "$BUNDLE/Contents/MacOS/anchor-host"
plutil -lint "$BUNDLE/Contents/Info.plist" >/dev/null
bundle_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' \
    "$BUNDLE/Contents/Info.plist")"
if [ "$bundle_version" != "$VERSION" ]; then
    echo "Info.plist says $bundle_version; workspace says $VERSION" >&2
    exit 1
fi
if [ ! -f "$BUNDLE/Contents/Resources/anchor.icns" ]; then
    echo "the bundle has no icon" >&2
    exit 1
fi
# A framework left outside the bundle would only work on a build machine.
if otool -L "$BUNDLE/Contents/MacOS/anchor" | grep -q "$QT_PREFIX"; then
    echo "the app still links Qt from the build prefix" >&2
    exit 1
fi

step "Assembling the update archive"
mkdir -p "$OUT_DIR"
ZIP="$OUT_DIR/anchor-$VERSION-macos.zip"
rm -f "$ZIP"
# `ditto` keeps the bundle's structure, permissions and signatures; `zip` does not.
ditto -c -k --sequesterRsrc --keepParent "$BUNDLE" "$ZIP"

cat <<EOF

== Result
  $BUNDLE
  $ZIP  ($(wc -c < "$ZIP" | tr -d ' ') bytes, version $VERSION)

Run it with:
  open "$BUNDLE"

First launch: right-click the app -> Open, because it is not notarized by Apple.
EOF
