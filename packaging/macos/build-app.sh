#!/usr/bin/env bash
# Builds Birdman64.app for macOS (Apple Silicon) from this checkout: the
# birdman64 binary (game C compiled in) behind a hand-rolled app bundle
# (Info.plist from Info.plist.in, icon made with sips + iconutil from
# assets/icon/birdman64-source.png). No Xcode project.
#
# Needs macOS 11+ on Apple Silicon with the Xcode Command Line Tools
# (`xcode-select --install`) and rustup; the decomp submodule and zig are
# fetched on first use.
#
# Usage: packaging/macos/build-app.sh [--debug]
#
# Output: dist/Birdman64.app, ad-hoc signed (codesign -s -). It is built
# outside target/ on purpose: an exe under a `target` folder counts as a
# developer build and keeps its files in the current folder, which is `/`
# for a double-clicked app. The app keeps them in
# ~/Library/Application Support/Birdman64 instead.
#
# The app contains the compiled game code: it is for your own use, not for
# sharing.
set -euo pipefail
cd "$(dirname "$0")/../.."

if [ "$(uname -s)" != Darwin ]; then
    echo "error: this script needs macOS (codesign, sips, iconutil, plutil)" >&2
    exit 1
fi
if [ "$(uname -m)" != arm64 ]; then
    echo "error: Birdman64 builds for Apple Silicon (M1 or newer) only;" >&2
    echo "       this shell reports $(uname -m) (an Intel Mac, or a Rosetta terminal)" >&2
    exit 1
fi
if ! xcrun --show-sdk-path > /dev/null 2>&1; then
    echo "error: the Xcode Command Line Tools are missing: run xcode-select --install" >&2
    exit 1
fi
if ! command -v cargo > /dev/null; then
    echo "error: Rust is missing: install it from https://rustup.rs, then open a new terminal" >&2
    exit 1
fi

PROFILE=release
CARGO_PROFILE=(--release)
while [ $# -gt 0 ]; do
    case "$1" in
        --debug) PROFILE=debug CARGO_PROFILE=() ;;
        *) echo "error: unknown argument $1" >&2; exit 1 ;;
    esac
    shift
done

# First-time setup, so a fresh clone builds with this one command: the decomp
# sources (submodule) and zig (compiles the game C).
[ -f decomp/Makefile ] || git submodule update --init decomp
if [ -z "${PW64_ZIG:-}" ] && [ ! -x tools/zig/zig ]; then
    cargo run -q -p pw64-cbuild --example get_zig --features fetch
fi

cargo build -p birdman64 --bin birdman64 ${CARGO_PROFILE[@]+"${CARGO_PROFILE[@]}"}
VERSION=$(grep -m 1 '^version' Cargo.toml | cut -d '"' -f 2)

APP=dist/Birdman64.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$PROFILE/birdman64" "$APP/Contents/MacOS/Birdman64"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@EXECUTABLE@/Birdman64/g" \
    packaging/macos/Info.plist.in > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" > /dev/null

# Icon: every size iconutil expects, from the 1024 px source.
ICONSET=$(mktemp -d)/AppIcon.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -z $s $s assets/icon/birdman64-source.png --out "$ICONSET/icon_${s}x${s}.png" > /dev/null
    d=$((s * 2))
    sips -z $d $d assets/icon/birdman64-source.png --out "$ICONSET/icon_${s}x${s}@2x.png" > /dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET")"
cp LICENSE README.md "$APP/Contents/Resources/"

# Apple Silicon runs only signed code; an ad-hoc signature is enough for an
# app built on this Mac (no Apple ID, no Gatekeeper prompt: nothing was
# downloaded, so there is no quarantine flag).
codesign -s - --force --deep "$APP"

# Smoke check: the binary starts on this system.
"$APP/Contents/MacOS/Birdman64" --version

echo
echo "Built $APP"
echo "Start it with: open $APP   (or drag it into Applications first)"
