# Benchmark results, one file per release

Each file is the JSON `scripts/bench.py` writes (format `prom-bench 1`):
the programs of `bench/programs/` and the kernels of `bench/typed/` on
every engine against the same programs in Rust (`bench/rust/`), and the
selfhost front end against the Rust one (spec/typed.md §6.19). There are
no thresholds yet (spec/typed.md §9, T11): the files are there to compare
one release with the next on the same machine.

Recording the numbers of a release, on a quiet machine, from the release
commit:

```sh
cargo build --release -p prom
python3 scripts/bench.py --phases --runs 5 \
    --label "<machine>, <anything that matters about it>" \
    --json bench/results/<version>-<os>-<arch>.json
git add bench/results/<version>-<os>-<arch>.json
```

`<os>-<arch>` as in the release archives (`darwin-arm64`, `linux-x86_64`,
...). CI runs the same script on `ubuntu-latest` for every push and pull
request, on the two default engines only (`--engines native,vm`), and keeps its JSON as the `bench-results` artifact of the `bench
programs` job; those runners are shared and vary by 10-20%, so compare a
release with the last one on one machine, not with CI.

| file | what |
|---|---|
| `0.9.0-dev-darwin-arm64.json` | `main` after 0.9.0 (PROM-77, commit 5631c50), Apple M1 Max, a developer machine shared with other work: the first numbers (PROM-62) |
| `0.10.0-darwin-arm64.json` | the release commit of 0.10.0, Apple M1 Max, a developer machine shared with other work |
| `0.11.0-darwin-arm64.json` | the release commit of 0.11.0, Apple M1 Max, a developer machine shared with other work (load average 6-9) |
| `0.12.0-darwin-arm64.json` | the release commit of 0.12.0, Apple M1 Max, a developer machine shared with other work |
| `0.13.0-darwin-arm64.json` | the release commit of 0.13.0, Apple M1 Max, a developer machine shared with other work |
| `0.14.0-darwin-arm64.json` | the release commit of 0.14.0, Apple M1 Max, a developer machine shared with other work |
| `0.15.0-darwin-arm64.json` | the release commit of 0.15.0, Apple M1 Max, a developer machine shared with other work (busy: see the 0.15.0 entry of CHANGELOG.md) |
| `0.16.0-darwin-arm64.json` | the release commit of 0.16.0, Apple M1 Max, a developer machine shared with other work (load average 8-12: see the 0.16.0 entry of CHANGELOG.md) |
| `0.17.0-darwin-arm64.json` | the release commit of 0.17.0, Apple M1 Max, a developer machine shared with other work (load average 8-10: see the 0.17.0 entry of CHANGELOG.md) |
