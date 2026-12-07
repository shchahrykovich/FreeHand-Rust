#!/bin/bash
# Sign a disk image, have Apple notarize it, and staple the ticket to it.
#
#   scripts/notarize.sh <image.dmg>
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

image="${1:-}"
[[ -f "$image" ]] || fh_die "usage: scripts/notarize.sh <image.dmg>"
fh_load_signing_env "$ROOT"
identity="$(fh_developer_id "${APPLE_TEAM_ID:-}")"
[[ -n "$identity" ]] || fh_die "no Developer ID Application identity in the keychain"
credentials=()
if lines="$(fh_notary_credentials)"; then
    while IFS= read -r line; do credentials+=("$line"); done <<<"$lines"
else
    fh_die "no notary credentials: copy scripts/notarize.env.example to .env.notarize, or set FH_NOTARIZE_ENV"
fi

fh_say "Signing the image"
codesign --force --sign "$identity" --timestamp "$image"
fh_say "Submitting to Apple (this takes a few minutes)"
xcrun notarytool submit "$image" "${credentials[@]}" --wait
fh_say "Stapling"
xcrun stapler staple "$image"
spctl --assess --type open --context context:primary-signature -v "$image"
fh_say "Notarized $image"
