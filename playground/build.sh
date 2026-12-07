#!/usr/bin/env bash
# Build the playground for the browser and copy it into the website.
#
#   playground/build.sh [site-dir]      (default: ../promlang.dev next to the repo)
#
# Needs: rustup target add wasm32-unknown-unknown
#        cargo install wasm-bindgen-cli --version 0.2.130   (same as Cargo.toml)
#        wasm-opt from binaryen (optional, makes the file smaller)
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
site="${1:-$repo/../promlang.dev}"
out="$repo/target/playground"

cd "$repo"
cargo build -p prom-playground --target wasm32-unknown-unknown --profile wasm
wasm-bindgen --target web --no-typescript --out-dir "$out" \
    target/wasm32-unknown-unknown/wasm/prom_playground.wasm

if command -v wasm-opt >/dev/null; then
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
        --enable-sign-ext --enable-mutable-globals \
        "$out/prom_playground_bg.wasm" -o "$out/prom_playground_bg.wasm"
else
    echo "note: wasm-opt not found; the .wasm file is larger than it needs to be" >&2
fi

mkdir -p "$site/play"
cp "$out/prom_playground.js" "$out/prom_playground_bg.wasm" "$site/play/"
cp examples/reply/reply.prom examples/review/review.prom \
    examples/shop/shop.prom examples/shop/prices.md \
    examples/email-triage/email-triage.prom examples/invoice-check/invoice-check.prom \
    examples/moderation/moderation.prom examples/moderation/moderation-vi.prom \
    examples/faq-bot/faq-bot.prom examples/faq-bot/faq.md \
    examples/invoice/invoice.prom "$site/play/"
# The gallery at /examples/ shows the examples of this repository as they are.
if [ -f "$site/tools/examples.mjs" ] && command -v node >/dev/null; then
    node "$site/tools/examples.mjs" "$repo" "$site"
fi
# The list of releases at /releases/, from CHANGELOG.md and the devlog's cards.
if [ -f "$site/tools/releases.mjs" ] && command -v node >/dev/null; then
    node "$site/tools/releases.mjs" "$repo" "$site"
fi
# Code blocks on the other pages are colored by the same lexer, ahead of time.
if [ -f "$site/tools/highlight.mjs" ] && command -v node >/dev/null; then
    node "$site/tools/highlight.mjs" "$site"
fi
wc -c "$site/play/prom_playground_bg.wasm" | awk '{printf "wasm: %d bytes\n", $1}'
gzip -9c "$site/play/prom_playground_bg.wasm" | wc -c | awk '{printf "wasm gzipped: %d bytes\n", $1}'
