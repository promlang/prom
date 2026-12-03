#!/usr/bin/env python3
"""Times `prom check --selfhost --no-cache selfhost` on the default engine
and fails when it is much slower than the baseline recorded for this
operating system (bench/selfhost-baseline.json).

    scripts/bench-selfhost.py [--prom target/release/prom] [--runs 11]
                              [--threshold 1.5] [--record]

The time is the best of `--runs` runs (wall time), after one run that fills
the user cache with the machine code of the selfhost programs, as a
user's second run finds it (spec/typed.md §6.7). `--record` writes the time
measured as the baseline of this operating system instead of comparing.
Used by .github/workflows/ci.yml; the baseline of a CI runner is the time
its own log prints, not the time on a developer's machine.
"""

import argparse
import json
import os
import platform
import subprocess
import sys
import tempfile
import time

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
baseline_file = os.path.join(root, "bench", "selfhost-baseline.json")

ap = argparse.ArgumentParser()
ap.add_argument("--prom", default=os.path.join(root, "target", "release", "prom"))
ap.add_argument("--runs", type=int, default=11)
ap.add_argument("--threshold", type=float, default=1.5)
ap.add_argument("--record", action="store_true")
args = ap.parse_args()

system = platform.system()  # Linux, Darwin, Windows
env = dict(os.environ)
for k in ["PROM_ENGINE", "PROM_INTERP", "PROM_NATIVE_BACKGROUND"]:
    env.pop(k, None)
cache = tempfile.mkdtemp(prefix="prom-bench-")
env["PROM_CACHE_DIR"] = cache
cmd = [args.prom, "check", "--selfhost", "--no-cache", "selfhost"]


def once():
    t = time.perf_counter()
    r = subprocess.run(cmd, cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    took = time.perf_counter() - t
    if r.returncode != 0:
        sys.exit(f"bench: `{' '.join(cmd)}` failed:\n{r.stderr.decode()}")
    return took * 1000


first = once()
times = [once() for _ in range(args.runs)]
best = min(times)
median = sorted(times)[len(times) // 2]
version = subprocess.run([args.prom, "--version"], capture_output=True, text=True).stdout.strip()
print(f"bench: {version} on {system}: prom check --selfhost --no-cache selfhost")
print(f"bench: first run {first:.1f} ms (user cache empty); best of {args.runs} {best:.1f} ms, median {median:.1f} ms")

try:
    baselines = json.load(open(baseline_file))
except FileNotFoundError:
    baselines = {}

if args.record:
    baselines[system] = round(best, 1)
    with open(baseline_file, "w") as f:
        json.dump(baselines, f, indent=2, sort_keys=True)
        f.write("\n")
    print(f"bench: recorded {best:.1f} ms as the baseline for {system}")
    sys.exit(0)

base = baselines.get(system)
if base is None:
    print(f"bench: no baseline for {system} in {os.path.relpath(baseline_file, root)}; nothing to compare")
    sys.exit(0)
limit = base * args.threshold
print(f"bench: baseline {base:.1f} ms, limit {limit:.1f} ms ({args.threshold}x); now {best / base:.2f}x")
if best > limit:
    sys.exit(f"bench: {best:.1f} ms is more than {args.threshold} times the baseline of {base:.1f} ms")
