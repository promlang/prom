#!/usr/bin/env bash
# Runs programs on the typed VM built for 32-bit WebAssembly, as the browser
# playground runs them, and checks that they give exactly what they give on
# the same VM built natively (PROM-143: values laid out for 64-bit pointers
# gave wrong answers, or crashed, in the playground).
#
#   scripts/wasm-vm.sh            build both, run everything, compare
#
# What runs, on each build (tools/wasm-vm, `prom-wasm-vm`):
#   - the offline tests of every project of the repository that has tests;
#   - the bench programs (bench/programs), each `main` with a small `n`;
#   - the selfhost lexer and parser (selfhost/, run as a user program) over
#     every .prom file of the repository.
# The WebAssembly build runs in Node (24 or later; see NODE below) with
# WASI, with the depth limit of native prom (PROM_WASM_MAX_DEPTH=1000), so that the tests that
# go too deep on purpose say the same.
#
# Needs: rustup target add wasm32-wasip1, and node (24 or later).
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo"

engine="${PROM_WASM_ENGINE:-vm}"
out="$repo/target/wasm-vm"
mkdir -p "$out"

PROM_WASM_MAX_DEPTH=1000 cargo build --locked --release -p prom-wasm-vm --target wasm32-wasip1
cargo build --locked --release -p prom-wasm-vm
native="$repo/target/release/prom-wasm-vm"
wasm="$repo/target/wasm32-wasip1/release/prom-wasm-vm.wasm"

# The projects with tests (a folder of modules once: the tool runs each
# project once), the bench programs and every .prom file. Only files that
# git keeps; the editors' grammar samples are not programs.
tested=()
all=()
while IFS= read -r f; do
    all+=("$f")
    # A project granted a folder to write tests files, folders and locks,
    # one granted environment variables tests them and the standard
    # streams, one granted programs to run runs them, and one granted tasks
    # runs tasks, and one with unsafe modules uses raw memory, which the
    # playground does not have (spec/system.md §16.3, §14): the checker
    # refuses it there (E0421), and only there.
    if grep -qs '^\(write\|environment\|run\|tasks\|unsafe\) *=' "$(dirname "$f")/prom.toml"; then continue; fi
    if grep -q '^test ' "$f"; then tested+=("$f"); fi
done < <(git ls-files '*.prom' | grep -v '^editors/' | sort)
runs=()
for f in bench/programs/*.prom; do
    case "$(basename "$f")" in
        startup.prom) n=1 ;;
        fib.prom) n=18 ;;
        *) n=2000 ;;
    esac
    runs+=("$f" main "{\"n\": $n}")
done

run_both() { # run_both <name> <args>...
    local name="$1"
    shift
    local started=$SECONDS
    local native_status=0 wasm_status=0
    # What each run prints is compared; what it says it runs (stderr,
    # with panics and the host's crash reports) is kept apart.
    "$native" --engine "$engine" "$@" >"$out/$name.native.txt" \
        2>"$out/$name.native.err" || native_status=$?
    "${node_cmd[@]}" --no-warnings tools/wasm-vm/run.mjs "$wasm" --engine "$engine" "$@" \
        >"$out/$name.wasm.txt" 2>"$out/$name.wasm.err" || wasm_status=$?
    # Both runs end the same way: a project with errors fails both.
    if [ "$native_status" -ne "$wasm_status" ]; then
        echo "FAIL $name: native exited with $native_status, WebAssembly with $wasm_status"
        echo "     last step started: $(grep '^running: ' "$out/$name.wasm.err" | tail -n 1)"
        grep -v '^running: ' "$out/$name.wasm.err" | head -n 30
        return 1
    fi
    local lines
    lines=$(wc -l <"$out/$name.native.txt" | tr -d ' ')
    if ! diff -u "$out/$name.native.txt" "$out/$name.wasm.txt" >"$out/$name.diff"; then
        echo "FAIL $name: WebAssembly differs from native ($lines lines natively):"
        head -n 60 "$out/$name.diff"
        return 1
    fi
    if [ "$lines" -eq 0 ]; then
        echo "FAIL $name: nothing ran"
        return 1
    fi
    echo "ok   $name: $lines lines the same ($((SECONDS - started)) s)"
}

# Node 22's V8 crashes now and then while a long WebAssembly call runs
# (SIGSEGV, or "Check failed: result.is_initialized()" in
# SafepointTable::FindEntry during a full garbage collection), on Linux and
# macOS alike, whatever the stack size (PROM-143). Node 24 and 25 and
# Chrome do not: a bug of that V8, not of prom. `NODE` names another node
# to run with (a command, split at spaces).
read -r -a node_cmd <<<"${NODE:-node}"
node_major=$("${node_cmd[@]}" -p 'process.versions.node.split(".")[0]')
if [ "$node_major" -lt 24 ]; then
    echo "error: Node $node_major; this needs Node 24 or later (set NODE to one)" >&2
    exit 2
fi

status=0
run_both tests tests "${tested[@]}" || status=1
run_both bench run "${runs[@]}" || status=1
run_both selfhost selfhost selfhost "${all[@]}" || status=1
exit $status
