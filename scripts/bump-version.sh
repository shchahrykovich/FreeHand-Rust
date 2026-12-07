#!/bin/bash
# Set the version of the next release of the port.
#
#   scripts/bump-version.sh                         write the next version into Cargo.toml, Cargo.lock and agent.rs
#   scripts/bump-version.sh --print                 print the next version, change nothing
#   scripts/bump-version.sh --next <current> <upstream>   print the next version after <current>
#
# The upstream version is __version__ on the Upstream branch. A new upstream version starts again without a
# revision (0.1.4); another release on the same upstream version adds one (0.1.3-r1, 0.1.3-r2). Homebrew upgrades
# a cask only when its version string changes, so every release needs a new one.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=release-lib.sh
. "$ROOT/scripts/release-lib.sh"

next_version() {
    local current="$1" upstream="$2" base rev=0
    base="${current%%-r*}"
    if [[ "$base" != "$upstream" ]]; then
        printf '%s\n' "$upstream"
        return
    fi
    [[ "$current" == *-r* ]] && rev="${current##*-r}"
    [[ "$rev" =~ ^[0-9]+$ ]] || fh_die "cannot read the revision of $current"
    printf '%s-r%d\n' "$upstream" $((10#$rev + 1))
}

mode=write
case "${1:-}" in
    --next) [[ $# == 3 ]] || fh_die "usage: --next <current> <upstream>"; next_version "$2" "$3"; exit 0 ;;
    --print) mode=print ;;
    "") ;;
    *) fh_die "unknown option $1" ;;
esac

upstream="$(git -C "$ROOT" show refs/heads/Upstream:src/freehand/__init__.py | sed -n 's/^__version__ = "\(.*\)"$/\1/p')"
[[ -n "$upstream" ]] || fh_die "cannot read __version__ on the Upstream branch"
current="$(fh_version "$ROOT/Cargo.toml")"
next="$(next_version "$current" "$upstream")"
if [[ $mode == print ]]; then
    printf '%s\n' "$next"
    exit 0
fi

sed -i '' -e "/^\[package\]/,/^\[/ s|^version = \".*\"|version = \"$next\"|" "$ROOT/Cargo.toml"
sed -i '' -e "s|^pub const VERSION: &str = \".*\";|pub const VERSION: \&str = \"$upstream\";|" \
    "$ROOT/src/runtime/agent.rs"
[[ "$(fh_version "$ROOT/Cargo.toml")" == "$next" ]] || fh_die "cannot write $next into Cargo.toml"
grep -q "^pub const VERSION: &str = \"$upstream\";" "$ROOT/src/runtime/agent.rs" || fh_die "cannot write agent.rs"
(cd "$ROOT" && cargo metadata --format-version 1 >/dev/null) || fh_die "cannot update Cargo.lock"
fh_say "Version $current -> $next (upstream $upstream)"
