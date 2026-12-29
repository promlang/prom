#!/bin/sh
# Check that a prom executable runs flows as machine code (the native
# engine, spec/typed.md §6.2.1) on this machine: the selfhost check on the
# machine code linked into prom when it was built (spec/typed.md §6.50),
# then on code compiled here (`PROM_SELFHOST_LINKED=0`), first into an
# empty cache, then loaded from it, then with the platform's own user
# cache.
#
#   scripts/native-smoke.sh <path to prom>
#
# Run from the repository root. Used by .github/workflows/ci.yml and
# release.yml.
set -eu

if [ $# -ne 1 ]; then
    echo "usage: scripts/native-smoke.sh <path to prom>" >&2
    exit 2
fi
prom=$1
# A relative folder: Windows executables started from Git Bash get it as is.
cache=.native-smoke-cache
rm -rf "$cache"
trap 'rm -rf "$cache"' EXIT

# run <label> <code from the cache: some (not all: compiled here)|all|any|linked> [env...]
run() {
    label=$1
    want=$2
    shift 2
    out=$(env PROM_ENGINE=native PROM_NATIVE_BACKGROUND=0 PROM_TYPED_STATS=1 "$@" \
        "$prom" check --selfhost --no-cache selfhost 2>&1) || {
        echo "$out"
        echo "error: $label: prom check failed" >&2
        exit 1
    }
    line=$(echo "$out" | grep '^typed-native: ' | head -n 1)
    echo "$label: $line"
    echo "$out" | grep 'not compiled' && {
        echo "error: $label: some flows were not compiled" >&2
        exit 1
    }
    # typed-native: <compiled> of <flows> flows compiled (<cached> from the cache) in <n> us
    # typed-native: <compiled> of <flows> flows compiled (<linked> linked into prom) in <n> us
    # Flows that run on the typed VM by design (`together`) are not
    # compiled: `typed-native:   <n> on the typed VM`.
    vm=$(echo "$out" | sed -n 's/^typed-native:   \([0-9]*\) on the typed VM$/\1/p' | head -n 1)
    set -- $line
    compiled=$2
    flows=$(( $4 - ${vm:-0} ))
    cached=${7#(}
    from=$8
    if [ -z "$compiled" ] || [ "$compiled" = 0 ] || [ "$compiled" != "$flows" ]; then
        echo "error: $label: expected every flow compiled" >&2
        exit 1
    fi
    case $want in
        some) [ "$from" = from ] && [ "$cached" -lt "$compiled" ] ;;
        all) [ "$from" = from ] && [ "$cached" = "$compiled" ] ;;
        linked) [ "$from" = linked ] && [ "$cached" = "$compiled" ] ;;
        *) [ "$from" = from ] ;;
    esac || {
        echo "error: $label: expected $want of the code from the cache, got $cached" >&2
        exit 1
    }
}

run "linked into prom" linked PROM_CACHE_DIR="$cache"
run "empty cache" some PROM_CACHE_DIR="$cache" PROM_SELFHOST_LINKED=0
run "from the cache" all PROM_CACHE_DIR="$cache" PROM_SELFHOST_LINKED=0
run "user cache" any PROM_SELFHOST_LINKED=0
run "user cache again" all PROM_SELFHOST_LINKED=0
echo "ok: the native engine runs on this machine"
