#!/bin/bash
# Release the app on GitHub: a notarized disk image on the release v<version> of $FH_GH_REPO.
#
#   scripts/publish.sh
#
# Every change must be committed and pushed first: the tag names the commit the image was built from. At the end
# the Homebrew tap gets the new version (scripts/update-tap.sh); FH_SKIP_TAP=1 leaves it.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

gh auth status >/dev/null 2>&1 || [[ -n "${GH_TOKEN:-}" ]] || fh_die "gh is not logged in: run gh auth login"
gh repo view "$FH_GH_REPO" >/dev/null 2>&1 || fh_die "cannot see $FH_GH_REPO"
fh_check_pushed "$ROOT"
target="$(git -C "$ROOT" rev-parse HEAD)"

"$ROOT/scripts/release.sh" --notarize

version="$(fh_version "$ROOT/Cargo.toml")"
image="$ROOT/dist/freehand-rust-$version.dmg"
name="$(basename "$image")"
tag="v$version"
[[ -f "$image" ]] || fh_die "$image was not built"
xcrun stapler validate "$image" >/dev/null 2>&1 || fh_die "$image is not notarized"

notes="${FH_RELEASE_NOTES:-Download $name below, open it, and drag $FH_APP_NAME to Applications. \
The app opens the Freehand window; the same program is the freehand command: \
$FH_APP_NAME.app/Contents/MacOS/freehand.}"
fh_say "Creating release $tag on $FH_GH_REPO"
if gh release view "$tag" -R "$FH_GH_REPO" >/dev/null 2>&1; then
    fh_say "Release $tag exists; replacing its image"
else
    gh release create "$tag" -R "$FH_GH_REPO" --target "$target" --latest --title "$FH_APP_NAME $version" \
        --notes "$notes"
fi
gh release upload "$tag" "$image" -R "$FH_GH_REPO" --clobber

url="https://github.com/$FH_GH_REPO/releases/download/$tag/$name"
remote_size="$(curl -sfIL "$url" | awk 'tolower($1) == "content-length:" { n = $2 } END { gsub(/\r/, "", n); print n }')"
local_size="$(stat -f %z "$image")"
[[ "$remote_size" == "$local_size" ]] || fh_die "uploaded size $remote_size differs from $local_size"
fh_say "Published $url"

if [[ "${FH_SKIP_TAP:-}" != "1" ]]; then
    "$ROOT/scripts/update-tap.sh"
fi
