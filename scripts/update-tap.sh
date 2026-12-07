#!/bin/bash
# Write a published release into the Homebrew tap: Casks/freehand-rust.rb of $FH_TAP_REPO, from
# packaging/homebrew/freehand-rust.rb with the release's version and the sha256 of its disk image.
#
#   scripts/update-tap.sh [--no-push]
#
# The tap is the clone in $FH_TAP_DIR (default ../homebrew-apps), else a fresh clone. The image hashed is the one
# on GitHub, so the cask names what Homebrew will download.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

push=1
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-push) push=0; shift ;;
        *) fh_die "unknown option $1" ;;
    esac
done

version="$(fh_version "$ROOT/Cargo.toml")"
name="freehand-rust-$version.dmg"
url="https://github.com/$FH_GH_REPO/releases/download/v$version/$name"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fh_say "Hashing $url"
curl -sfL -o "$work/$name" "$url" || fh_die "cannot download $url: publish the release first"
sha="$(shasum -a 256 "$work/$name" | awk '{ print $1 }')"

tap="${FH_TAP_DIR:-$ROOT/../homebrew-apps}"
if [[ -d "$tap/.git" ]]; then
    [[ -z "$(git -C "$tap" status --porcelain)" ]] || fh_die "the tap $tap has uncommitted changes"
    # a new tap has no branch on GitHub to pull from yet
    if git -C "$tap" rev-parse -q --verify '@{u}' >/dev/null 2>&1; then
        git -C "$tap" pull -q --ff-only || fh_die "cannot pull the tap $tap"
    fi
else
    tap="$work/tap"
    git clone -q "https://github.com/$FH_TAP_REPO.git" "$tap" || fh_die "cannot clone $FH_TAP_REPO"
fi

cask="$tap/Casks/freehand-rust.rb"
mkdir -p "$tap/Casks"
sed -e "s|^  version \".*\"|  version \"$version\"|" -e "s|^  sha256 \".*\"|  sha256 \"$sha\"|" \
    "$ROOT/packaging/homebrew/freehand-rust.rb" > "$cask"
grep -q "^  version \"$version\"" "$cask" && grep -q "^  sha256 \"$sha\"" "$cask" || fh_die "cannot set the version in $cask"
ruby -c "$cask" >/dev/null || fh_die "$cask is not valid Ruby"

if [[ -z "$(git -C "$tap" status --porcelain)" ]]; then
    fh_say "The tap already has freehand-rust $version"
    exit 0
fi
git -C "$tap" add Casks/freehand-rust.rb
git -C "$tap" commit -q -m "freehand-rust $version"
if [[ $push == 1 ]]; then
    git -C "$tap" push -q origin HEAD:main
    fh_say "Tap updated: brew install --cask ${FH_TAP_REPO%/homebrew-*}/${FH_TAP_REPO#*/homebrew-}/freehand-rust"
else
    fh_say "Tap committed in $tap, not pushed"
fi
