#!/bin/sh
# Check that the tests (and the prom commands they run: run, test, serve,
# lsp, build, trace, replay) leave nothing in the system's temporary
# folder: run `cargo test` with TMPDIR set to a new, empty folder, then
# fail if any `prom-*` entry is left in it.
#
#   scripts/temp-check.sh [arguments for cargo test]     default: --workspace
#
# Run from the repository root.
set -eu

if [ $# -eq 0 ]; then
    set -- --workspace
fi
base=${TMPDIR:-/tmp}
tmp=$(mktemp -d "${base%/}/temp-check.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

status=0
TMPDIR=$tmp cargo test "$@" || status=$?

left=$(cd "$tmp" && ls -A | grep '^prom-' || true)
if [ -n "$left" ]; then
    echo "error: left in the temporary folder ($(echo "$left" | wc -l | tr -d ' ') entries):" >&2
    echo "$left" | sed 's/^/    /' >&2
    exit 1
fi
others=$(ls -A "$tmp")
if [ -n "$others" ]; then
    echo "note: left by other programs (not prom's):" >&2
    echo "$others" | sed 's/^/    /' >&2
fi
if [ "$status" -ne 0 ]; then
    echo "error: cargo test failed" >&2
    exit "$status"
fi
echo "ok: nothing of prom's left in the temporary folder"
