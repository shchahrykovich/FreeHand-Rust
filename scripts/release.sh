#!/bin/bash
# Build the app signed with Developer ID and put it in dist/freehand-rust-<version>.dmg.
#
#   scripts/release.sh [--notarize]
#
# The version is not bumped here: it is Cargo.toml's, which follows the upstream Python version (see AGENTS.md).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

notarize=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --notarize) notarize=1; shift ;;
        *) fh_die "unknown option $1" ;;
    esac
done

version="$(fh_version "$ROOT/Cargo.toml")"
"$ROOT/scripts/build-app.sh" --developer-id

mkdir -p "$ROOT/dist"
DMG="$ROOT/dist/freehand-rust-$version.dmg"
fh_say "Making $DMG"
staging="$(mktemp -d)"
ditto "$ROOT/build/$FH_APP_NAME.app" "$staging/$FH_APP_NAME.app"
ln -s /Applications "$staging/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "$FH_APP_NAME $version" -srcfolder "$staging" -fs HFS+ -format UDZO -ov "$DMG"
rm -rf "$staging"

if [[ $notarize == 1 ]]; then
    "$ROOT/scripts/notarize.sh" "$DMG"
fi
fh_say "Done: $DMG"
