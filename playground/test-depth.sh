#!/usr/bin/env bash
# Check, in headless Chrome, that deep recursion in the playground ends with
# prom's own "too deep" error and never crashes the WebAssembly module, and
# measure how deep the browser's stack really goes.
#
#   playground/test-depth.sh
#
# It builds two copies of the playground the way build.sh does:
#   - the real one, whose limit is 250 levels (MAX_DEPTH in src/runtime.rs):
#     Check, Test and Run at 250 levels work, at 251 they give the error;
#     the prom checker, which goes 1000 levels deep as in `prom check`,
#     checks 196 nested `if` blocks and finds 197 too deep, as it does there;
#   - a probe built with PROM_WASM_MAX_DEPTH=1000000, so that only the
#     browser stops it: the deepest run that still works is measured, and
#     must be at least twice the limit, and the deepest blocks the prom
#     checker checks, at least twice 196.
#
# Needs: what build.sh needs, Node 22 or later (it talks to Chrome over the
# DevTools protocol, no packages), python3, and Chrome. Set CHROME to the
# browser to use if it is not found.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
out="$repo/target/playground-depth"
cd "$repo"

build() { # build <dir> <target-dir>
    cargo build -p prom-playground --target wasm32-unknown-unknown --profile wasm \
        --target-dir "$2"
    wasm-bindgen --target web --no-typescript --out-dir "$1" \
        "$2/wasm32-unknown-unknown/wasm/prom_playground.wasm"
    if command -v wasm-opt >/dev/null; then
        wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
            --enable-sign-ext --enable-mutable-globals \
            "$1/prom_playground_bg.wasm" -o "$1/prom_playground_bg.wasm"
    fi
}

mkdir -p "$out"
build "$out/real" "$repo/target"
# Its own target folder, so the two builds do not undo each other.
PROM_WASM_MAX_DEPTH=1000000 build "$out/probe" "$repo/target/depth-probe"

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$out" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null' EXIT

node playground/test-depth.mjs "http://127.0.0.1:$port"
