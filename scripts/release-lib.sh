# Shared by the release scripts (after ../localcron/scripts/release-lib.sh).
FH_APP_NAME="Freehand Rust"
# not the Python desktop app's id (com.microsoft.freehand): this is another program
FH_BUNDLE_ID="io.github.shchahrykovich.freehand-rust"
FH_GH_REPO="${FH_GH_REPO:-shchahrykovich/FreeHand-Rust}"
FH_TAP_REPO="${FH_TAP_REPO:-shchahrykovich/homebrew-apps}"
FH_MIN_MACOS="13.0"

# The version of [package] in Cargo.toml.
fh_version() {
    awk '
        /^\[package\]/ { in_pkg = 1; next }
        /^\[/          { in_pkg = 0 }
        in_pkg && /^version[[:space:]]*=/ { gsub(/[",]/, "", $3); print $3; exit }
    ' "$1"
}

# The notary credentials: the environment wins; else $FH_NOTARIZE_ENV, else .env.notarize in the repository.
# FH_NOTARIZE_ENV lets another project's file serve, for example ../localcron/.env.notarize.
fh_load_signing_env() {
    if [[ -n "${APPLE_ID:-}${APPLE_API_KEY:-}" ]]; then
        return 0
    fi
    local file="${FH_NOTARIZE_ENV:-$1/.env.notarize}"
    if [[ -f "$file" ]]; then
        # shellcheck disable=SC1090
        . "$file"
    fi
    return 0
}

# The "Developer ID Application" identity in the keychain, of APPLE_TEAM_ID when that is set.
fh_developer_id() {
    local team="${1:-}" found=""
    if [[ -n "$team" ]]; then
        found="$(security find-identity -v -p codesigning 2>/dev/null | awk -v want="($team)" '
            /Developer ID Application/ && index($0, want) { print $2; exit }')"
    fi
    if [[ -z "$found" ]]; then
        found="$(security find-identity -v -p codesigning 2>/dev/null | awk '
            /Developer ID Application/ { print $2; exit }')"
    fi
    printf '%s' "$found"
}

# notarytool's arguments for the credentials loaded, one per line; fails when there are none.
fh_notary_credentials() {
    if [[ -n "${APPLE_API_KEY:-}" && -n "${APPLE_API_KEY_ID:-}" && -n "${APPLE_API_ISSUER:-}" ]]; then
        printf '%s\n' --key "$APPLE_API_KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER"
        return 0
    fi
    if [[ -n "${APPLE_ID:-}" && -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" && -n "${APPLE_TEAM_ID:-}" ]]; then
        printf '%s\n' --apple-id "$APPLE_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD" --team-id "$APPLE_TEAM_ID"
        return 0
    fi
    return 1
}

# A release tags a commit on GitHub: what is built must be that commit, with nothing more.
fh_check_pushed() {
    local root="$1" dirty ahead behind
    git -C "$root" fetch -q origin main || fh_die "cannot fetch origin main"
    dirty="$(git -C "$root" status --porcelain --untracked-files=no)"
    [[ -z "$dirty" ]] || fh_die "uncommitted changes would be in the image but not in the tag; commit and push them:"$'\n'"$dirty"
    ahead="$(git -C "$root" rev-list --count origin/main..HEAD)"
    [[ "$ahead" == 0 ]] || fh_die "$ahead commit(s) are not on GitHub, so the tag would not have them: git push origin main"
    behind="$(git -C "$root" rev-list --count HEAD..origin/main)"
    [[ "$behind" == 0 ]] || fh_die "HEAD is $behind commit(s) behind origin/main: git pull first"
}

fh_die() { printf 'error: %s\n' "$*" >&2; exit 1; }
fh_say() { printf '==> %s\n' "$*"; }
