#!/bin/bash
# Build "Freehand Rust.app": the freehand program, opened by Finder as the window (`freehand app`).
#
#   scripts/build-app.sh [--developer-id] [--out <dir>]
#
# The default signature is ad-hoc: the app runs on this Mac, other Macs warn. --developer-id signs with the
# "Developer ID Application" identity in the keychain and the hardened runtime, as notarization requires.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

identity="-"
out="$ROOT/build"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --developer-id)
            fh_load_signing_env "$ROOT"
            identity="$(fh_developer_id "${APPLE_TEAM_ID:-}")"
            [[ -n "$identity" ]] || fh_die "no Developer ID Application identity in the keychain"
            shift ;;
        --out) out="$2"; shift 2 ;;
        *) fh_die "unknown option $1" ;;
    esac
done

version="$(fh_version "$ROOT/Cargo.toml")"
[[ -n "$version" ]] || fh_die "cannot read the version from Cargo.toml"
APP="$out/$FH_APP_NAME.app"
# macOS wants numbers in the bundle versions: 0.1.3-r2 is the short version 0.1.3 and the build 0.1.3.2.
short_version="${version%%-r*}"
bundle_version="$short_version.0"
[[ "$version" == *-r* ]] && bundle_version="$short_version.${version##*-r}"

fh_say "Building freehand $version"
(cd "$ROOT" && cargo build --release --quiet)

fh_say "Assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$ROOT/target/release/freehand" "$APP/Contents/MacOS/freehand"
sed -e "s|@SHORT_VERSION@|$short_version|g" -e "s|@BUNDLE_VERSION@|$bundle_version|g" \
    -e "s|@BUNDLE_ID@|$FH_BUNDLE_ID|g" -e "s|@APP_NAME@|$FH_APP_NAME|g" \
    -e "s|@MIN_MACOS@|$FH_MIN_MACOS|g" "$ROOT/scripts/Info.plist.in" > "$APP/Contents/Info.plist"
plutil -lint -s "$APP/Contents/Info.plist"

icon_cache="$ROOT/build/AppIcon.icns"
if [[ ! -f "$icon_cache" || "$ROOT/assets/icon-mac.png" -nt "$icon_cache" ]]; then
    fh_say "Making the icon"
    tmp="$(mktemp -d)"
    mkdir "$tmp/AppIcon.iconset"
    for s in 16 32 128 256 512; do
        sips -z $s $s "$ROOT/assets/icon-mac.png" --out "$tmp/AppIcon.iconset/icon_${s}x${s}.png" >/dev/null
        sips -z $((s * 2)) $((s * 2)) "$ROOT/assets/icon-mac.png" \
            --out "$tmp/AppIcon.iconset/icon_${s}x${s}@2x.png" >/dev/null
    done
    mkdir -p "$ROOT/build"
    iconutil -c icns "$tmp/AppIcon.iconset" -o "$icon_cache"
    rm -rf "$tmp"
fi
cp "$icon_cache" "$APP/Contents/Resources/AppIcon.icns"

fh_say "Signing ($([[ "$identity" == "-" ]] && echo ad-hoc || echo "Developer ID"))"
if [[ "$identity" == "-" ]]; then
    codesign --force --sign - --timestamp=none "$APP"
else
    codesign --force --options runtime --timestamp --sign "$identity" "$APP"
fi
codesign --verify --deep --strict "$APP"
"$APP/Contents/MacOS/freehand" --version >/dev/null || fh_die "the bundled program does not run"
fh_say "Built $APP ($version)"
