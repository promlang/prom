#!/usr/bin/env python3
"""Times prom programs on every engine against the same programs in Rust,
and the selfhost front end against the Rust one (spec/typed.md §6.19, T11).

    scripts/bench.py [--prom target/release/prom] [--runs 5]
                     [--engines native,vm,vm-dyn,native-dyn,tree]
                     [--only fib,text] [--budget 4] [--phases]
                     [--no-selfhost] [--json target/bench/results.json]
                     [--label "..."] [--no-build]

Programs: bench/programs/*.prom (one flow `main n`) and the three kernels
of bench/typed/kernels.prom; each has a Rust twin in bench/rust/src/bin/,
the same algorithm in safe Rust with std only, built with `--release`.
Every program prints a checksum: each engine must print the one Rust
prints, or the run is reported as a disagreement (and the script exits
with status 1 after printing everything).

Times are wall time of the whole process (`prom run` or the Rust binary),
the best of `--runs` runs after one run that is not counted (for `native`,
that run compiles the flows into the project's cache; the timed runs load
them from it, `PROM_NATIVE_BACKGROUND=0`). `startup` is a program that does
nothing, to read the others against. An engine whose uncounted run takes
longer than `--budget` seconds is timed on the smaller size of the program
instead, its time scaled up by the work of each size and marked `~`.

The selfhost rows time `prom check --selfhost --no-cache selfhost` on each
engine against `prom check --rust-frontend --no-cache selfhost` (the Rust
front end, kept for one release; spec/typed.md §6.55); the programs run
with the default front end, the one written in prom on the typed engines.
`--phases` also runs `tests/selfhost_bench.rs`'s `phases` (lexer, parser
and checker in one process, processor time) on each engine, which builds
that test in release first.

No thresholds: the numbers are recorded, not judged (spec/typed.md §9,
T11). CI uploads the JSON; a release commits it as
bench/results/<version>-<os>-<arch>.json (bench/results/README.md).
"""

import argparse
import datetime
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ENGINES = ["native", "vm", "vm-dyn", "native-dyn", "tree"]
PHI = 1.618033988749895

# name, file (under the work folder), flow, size, smaller size, work(n).
linear = lambda n: n  # noqa: E731
BENCHES = [
    ("startup", "programs/startup.prom", "main", 1, None, linear),
    ("loops", "programs/loops.prom", "main", 25_000_000, 2_500_000, linear),
    ("collatz", "programs/collatz.prom", "main", 1_000_000, 100_000, linear),
    ("fib", "programs/fib.prom", "main", 34, 29, lambda n: PHI**n),
    ("lists", "programs/lists.prom", "main", 3_000_000, 300_000, linear),
    ("records", "programs/records.prom", "main", 10_000, 1_000, linear),
    ("tables", "programs/tables.prom", "main", 2_000_000, 200_000, linear),
    ("text", "programs/text.prom", "main", 200_000, 20_000, linear),
    ("choices", "programs/choices.prom", "main", 5_000_000, 500_000, linear),
    ("scan", "typed/kernels.prom", "scan", 3_000_000, 300_000, linear),
    ("descend", "typed/kernels.prom", "descend", 250_000, 25_000, linear),
    ("names", "typed/kernels.prom", "names", 2_000_000, 200_000, linear),
]

ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
ap.add_argument("--prom", default=os.path.join(root, "target", "release", "prom"))
ap.add_argument("--runs", type=int, default=5)
ap.add_argument("--engines", default=",".join(ENGINES))
ap.add_argument("--only", default="")
ap.add_argument("--budget", type=float, default=4.0, help="seconds")
ap.add_argument("--phases", action="store_true")
ap.add_argument("--no-selfhost", action="store_true")
ap.add_argument("--json", default=os.path.join(root, "target", "bench", "results.json"))
ap.add_argument("--label", default="")
ap.add_argument("--no-build", action="store_true")
args = ap.parse_args()

engines = [e for e in args.engines.split(",") if e]
for e in engines:
    if e not in ENGINES:
        sys.exit(f"bench: unknown engine {e!r} (one of {', '.join(ENGINES)})")
only = {b for b in args.only.split(",") if b}
benches = [b for b in BENCHES if not only or b[0] in only]

work = os.path.join(root, "target", "bench-work")
rust_target = os.path.join(root, "target", "bench-rust")
rust_bin = os.path.join(rust_target, "release")


def log(msg):
    print(msg, file=sys.stderr, flush=True)


def sh(cmd, **kw):
    return subprocess.run(cmd, check=True, text=True, capture_output=True, **kw).stdout.strip()


# ----- set-up -----

if not args.no_build:
    log("bench: building the Rust programs (bench/rust, --release)")
    subprocess.run(
        ["cargo", "build", "--release", "--quiet", "--manifest-path",
         os.path.join(root, "bench", "rust", "Cargo.toml"), "--target-dir", rust_target],
        check=True,
    )

# The programs run from a copy, so the caches they fill stay out of bench/.
shutil.rmtree(work, ignore_errors=True)
shutil.copytree(os.path.join(root, "bench", "programs"), os.path.join(work, "programs"))
shutil.copytree(os.path.join(root, "bench", "typed"), os.path.join(work, "typed"))
user_cache = os.path.join(work, "user-cache")
os.makedirs(user_cache)

base_env = dict(os.environ)
for k in ["PROM_ENGINE", "PROM_INTERP", "PROM_NATIVE_BACKGROUND", "PROM_PERF_MAP", "PROM_NATIVE_CLIF"]:
    base_env.pop(k, None)
base_env["PROM_CACHE_DIR"] = user_cache


def engine_env(engine):
    env = dict(base_env)
    env["PROM_ENGINE"] = engine
    env["PROM_NATIVE_BACKGROUND"] = "0"
    return env


def timed(cmd, env=None, cwd=None):
    """Runs `cmd`; gives (milliseconds of wall time, stdout, error or None)."""
    t = time.perf_counter()
    r = subprocess.run(cmd, env=env, cwd=cwd, capture_output=True, text=True)
    ms = (time.perf_counter() - t) * 1000
    if r.returncode != 0:
        return ms, r.stdout.strip(), (r.stderr.strip() or f"exit status {r.returncode}")[-2000:]
    return ms, r.stdout.strip(), None


def best(cmd, env=None, cwd=None):
    """One uncounted run, then the best of `--runs`: (best, first, stdout, error)."""
    first, out, err = timed(cmd, env, cwd)
    if err:
        return None, first, out, err
    times = []
    for _ in range(args.runs):
        ms, out2, err = timed(cmd, env, cwd)
        if err:
            return None, first, out2, err
        if out2 != out:
            return None, first, out2, f"printed {out2!r} after {out!r}"
        times.append(ms)
    return min(times), first, out, None


def prom_cmd(file, flow, n):
    return [args.prom, "run", file, "--flow", flow, "--input", json.dumps({"n": n}), "--no-trace"]


def machine():
    system = platform.system()
    cpu = platform.processor() or platform.machine()
    try:
        if system == "Darwin":
            cpu = sh(["sysctl", "-n", "machdep.cpu.brand_string"])
        elif system == "Linux":
            for line in open("/proc/cpuinfo"):
                if line.startswith("model name"):
                    cpu = line.split(":", 1)[1].strip()
                    break
    except (OSError, subprocess.CalledProcessError):
        pass
    return {"os": system, "arch": platform.machine(), "cpu": cpu, "cpus": os.cpu_count()}


def git_commit():
    try:
        return sh(["git", "rev-parse", "--short", "HEAD"], cwd=root)
    except (OSError, subprocess.CalledProcessError):
        return None


# ----- the programs -----

results = []
disagreements = []
for name, file, flow, n, small, work_of in benches:
    path = os.path.join(work, file)
    rust = os.path.join(rust_bin, name)
    rust_ms, _, rust_out, err = best([rust, str(n)])
    if err:
        sys.exit(f"bench: the Rust program {name} failed: {err}")
    row = {"name": name, "file": file, "flow": flow, "n": n,
           "rust": {"ms": round(rust_ms, 2), "checksum": rust_out}, "engines": {}}
    small_checksum = None
    for engine in engines:
        env = engine_env(engine)
        cell = {"n": n, "scaled": False}
        ms, first, out, err = None, None, None, None
        first, out, err = timed(prom_cmd(path, flow, n), env, os.path.dirname(path))
        want = rust_out
        if err is None and first > args.budget * 1000 and small is not None:
            # Too slow for the full size: the smaller one, scaled.
            if small_checksum is None:
                _, small_checksum, serr = timed([rust, str(small)])
                if serr:
                    sys.exit(f"bench: the Rust program {name} {small} failed: {serr}")
            cell.update({"n": small, "scaled": True, "full_size_ms": round(first, 1)})
            want = small_checksum
            ms, first, out, err = best(prom_cmd(path, flow, small), env, os.path.dirname(path))
            if ms is not None:
                ms *= work_of(n) / work_of(small)
        elif err is None:
            ms, _, out, err = best(prom_cmd(path, flow, n), env, os.path.dirname(path))
        cell["first_ms"] = round(first, 1) if first is not None else None
        cell["checksum"] = out
        if err:
            cell["error"] = err
            disagreements.append({"benchmark": name, "engine": engine, "n": cell["n"],
                                  "rust": want, "prom": out, "error": err})
        elif out != want:
            cell["agrees"] = False
            disagreements.append({"benchmark": name, "engine": engine, "n": cell["n"],
                                  "rust": want, "prom": out})
        else:
            cell["agrees"] = True
        if ms is not None:
            cell["ms"] = round(ms, 2)
            cell["ratio"] = round(ms / rust_ms, 2)
        row["engines"][engine] = cell
        mark = "~" if cell["scaled"] else ""
        log(f"bench: {name:<8} {engine:<10} {mark}{cell.get('ms', float('nan')):9.1f} ms"
            f"  (Rust {rust_ms:.1f} ms){'' if cell.get('agrees') else '  DISAGREES'}")
    results.append(row)

# ----- the selfhost front end -----

selfhost = None
if not args.no_selfhost:
    selfhost = {"command": "prom check --selfhost --no-cache selfhost", "engines": {}}
    ms, _, _, err = best([args.prom, "check", "--rust-frontend", "--no-cache", "selfhost"],
                         base_env, root)
    if err:
        sys.exit(f"bench: prom check selfhost failed: {err}")
    selfhost["rust_front_end_ms"] = round(ms, 2)
    log(f"bench: selfhost check, Rust front end {ms:.1f} ms")
    for engine in engines:
        cmd = [args.prom, "check", "--selfhost", "--no-cache", "selfhost"]
        first, _, err = timed(cmd, engine_env(engine), root)
        cell = {"first_ms": round(first, 1)}
        if err:
            cell["error"] = err
        elif first > args.budget * 1000 * 4:
            cell["skipped"] = f"one run took {first / 1000:.1f} s"
        else:
            ms, _, _, err = best(cmd, engine_env(engine), root)
            if err:
                cell["error"] = err
            else:
                cell["ms"] = round(ms, 2)
                cell["ratio"] = round(ms / selfhost["rust_front_end_ms"], 2)
        selfhost["engines"][engine] = cell
        log(f"bench: selfhost check {engine:<10} {cell.get('ms', float('nan')):9.1f} ms")

    if args.phases:
        log("bench: building tests/selfhost_bench.rs (--release)")
        subprocess.run(["cargo", "test", "--release", "--quiet", "--test", "selfhost_bench",
                        "--no-run"], cwd=root, check=True)
        selfhost["phases"] = {"columns": ["lexer", "parser", "checker", "in-process", "command"],
                              "unit": "ms (processor time; command: wall time)", "engines": {}}
        row_re = re.compile(r"^\s*" + r"\s+".join([r"([\d.]+) ms"] * 5) + r"\s+(\S+) \((.*)\)$")
        for engine in engines:
            if engine == "tree":
                selfhost["phases"]["engines"][engine] = {"skipped": "too slow to be useful"}
                continue
            env = dict(engine_env(engine))
            env["PROM_BENCH_RUNS"] = str(args.runs)
            r = subprocess.run(["cargo", "test", "--release", "--quiet", "--test", "selfhost_bench",
                                "phases", "--", "--ignored", "--nocapture"],
                               cwd=root, env=env, capture_output=True, text=True)
            rows = {}
            for line in r.stderr.splitlines():
                m = row_re.match(line)
                if m:
                    key = m.group(6) + (" rust" if "Rust front end" in m.group(7) else "")
                    rows[key] = [float(m.group(i)) for i in range(1, 6)]
            if r.returncode != 0 or not rows:
                rows = {"error": r.stderr[-2000:]}
            selfhost["phases"]["engines"][engine] = rows
            log(f"bench: phases {engine}: {rows}")

# ----- the report -----

version = sh([args.prom, "--version"])
report = {
    "format": "prom-bench 1",
    "label": args.label,
    "prom": version,
    "commit": git_commit(),
    "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "machine": machine(),
    "runs": args.runs,
    "budget_s": args.budget,
    "timing": "wall time of the process, best of `runs` after one uncounted run",
    "engines": engines,
    "benchmarks": results,
    "selfhost": selfhost,
    "disagreements": disagreements,
}
os.makedirs(os.path.dirname(os.path.abspath(args.json)), exist_ok=True)
with open(args.json, "w") as f:
    json.dump(report, f, indent=2)
    f.write("\n")


def cell_text(c):
    if c is None or "ms" not in c:
        return "error" if c and "error" in c else "-"
    mark = "~" if c.get("scaled") else ""
    bad = "" if c.get("agrees", True) else "!"
    return f"{bad}{mark}{c['ms']:.1f} ({c['ratio']:.1f}x)"


m = report["machine"]
print(f"{version} ({report['commit']}), {m['cpu']}, {m['os']} {m['arch']}; "
      f"best of {args.runs}, wall time in ms (ratio to Rust)")
head = f"{'benchmark':<10} {'n':>10} {'rust':>9}  " + "  ".join(f"{e:>17}" for e in engines)
print(head)
print("-" * len(head))
for row in results:
    cells = "  ".join(f"{cell_text(row['engines'].get(e)):>17}" for e in engines)
    print(f"{row['name']:<10} {row['n']:>10} {row['rust']['ms']:>9.1f}  {cells}")
if selfhost:
    cells = "  ".join(f"{cell_text(selfhost['engines'].get(e)):>17}" for e in engines)
    print(f"{'selfhost':<10} {'check':>10} {selfhost['rust_front_end_ms']:>9.1f}  {cells}")
    for engine, rows in selfhost.get("phases", {}).get("engines", {}).items():
        for key, vals in rows.items():
            if isinstance(vals, list):
                print(f"phases {engine:<10} {key:<16} lexer {vals[0]:.1f}, parser {vals[1]:.1f}, "
                      f"checker {vals[2]:.1f}, in-process {vals[3]:.1f}, command {vals[4]:.1f} ms")
print("~: timed on the smaller size and scaled; !: the checksum differs from Rust's")
print(f"JSON: {os.path.relpath(os.path.abspath(args.json), root)}")
if disagreements:
    print(f"bench: {len(disagreements)} disagreement(s) with Rust:")
    for d in disagreements:
        print(f"  {d['benchmark']} n={d['n']} on {d['engine']}: Rust {d['rust']!r}, prom {d['prom']!r}"
              + (f", error: {d['error'].splitlines()[-1]}" if d.get("error") else ""))
    sys.exit(1)
