#!/usr/bin/env bash
# The seed the selfhost programs are compiled from when prom is built
# (stage0/seed/selfhost.seed, spec/typed.md §6.57).
#
#   scripts/refresh-seed.sh          build prom from the seed in the repository,
#                                    check the fixed point, and replace the seed
#                                    with what the build read (the selfhost
#                                    sources as they are now)
#   scripts/refresh-seed.sh --check  the same, but only say whether the seed is
#                                    up to date; the seed is left as it is
#
# Either way the build runs the seed's selfhost programs over the selfhost
# sources (stage 1), makes what they read a seed and runs it again (stage 2),
# and fails unless both read the sources the same, byte for byte
# (PROM_SEED_CHECK=1). A seed that is not up to date is not an error: any seed
# that can still compile the sources builds the same prom. Refresh it in the
# same change as anything it cannot compile any more (spec/typed.md §6.57).
set -euo pipefail

cd "$(dirname "$0")/.."
check=0
case "${1:-}" in
  --check) check=1 ;;
  "") ;;
  *) echo "usage: scripts/refresh-seed.sh [--check]" >&2; exit 2 ;;
esac

seed=stage0/seed/selfhost.seed
out=$(mktemp "${TMPDIR:-/tmp}/prom-seed.XXXXXX")
trap 'rm -f "$out"' EXIT

PROM_SEED_CHECK=1 PROM_SEED_OUT="$out" cargo build -q -p prom
echo "fixed point: stage 1 and stage 2 read the selfhost sources the same ($(wc -c < "$out" | tr -d ' ') bytes)"

if cmp -s "$out" "$seed"; then
  echo "the seed is up to date"
elif [ "$check" = 1 ]; then
  echo "the seed is older than the selfhost sources (it still compiles them; scripts/refresh-seed.sh refreshes it)"
else
  cp "$out" "$seed"
  echo "refreshed $seed ($(wc -c < "$seed" | tr -d ' ') bytes)"
fi
