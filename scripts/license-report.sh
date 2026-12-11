#!/bin/sh
# THIRD_PARTY_LICENSES.html: the licence report shipped in every release
# archive. Run after any change to Cargo.lock, Cargo.toml or about.toml.
#
#   scripts/license-report.sh           write it
#   scripts/license-report.sh --check   fail if it's out of date (CI, release)
#
# Needs cargo-about 0.9.1. Carriage returns are stripped: some crates ship
# CRLF licence files, and the report must be byte-identical everywhere.
set -eu
cd "$(dirname "$0")/.."
raw="$(mktemp)"
generated="$(mktemp)"
trap 'rm -f "$raw" "$generated"' EXIT
cargo fetch --locked --quiet
cargo about generate --locked --offline --fail --all-features \
    about.hbs --output-file "$raw"
tr -d '\r' < "$raw" > "$generated"
if [ "${1:-}" = --check ]; then
    if ! cmp -s THIRD_PARTY_LICENSES.html "$generated"; then
        echo "THIRD_PARTY_LICENSES.html is out of date: run scripts/license-report.sh" >&2
        diff THIRD_PARTY_LICENSES.html "$generated" | head -40 >&2 || true
        exit 1
    fi
else
    cp "$generated" THIRD_PARTY_LICENSES.html
fi
