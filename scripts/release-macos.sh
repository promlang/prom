#!/bin/sh
# Build the macOS archives on a Mac and add them to an existing GitHub
# release, then rewrite SHA256SUMS so the installers can verify them.
#
#   scripts/release-macos.sh <version>      e.g. scripts/release-macos.sh 0.1.0
#
# Needs: rustup targets aarch64-apple-darwin and x86_64-apple-darwin, gh.
set -eu
version=$1
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
for target in aarch64-apple-darwin x86_64-apple-darwin; do
    # Same as the release workflow: with the native engine (spec/typed.md §6.9).
    cargo build --release --locked -p prom --target "$target"
    cargo build --release --locked -p prom-provider-anthropic -p prom-provider-claude-code --target "$target"
    # The Intel build runs under Rosetta 2 on an Apple silicon Mac.
    scripts/native-smoke.sh "target/$target/release/prom"
    scripts/package.sh "$version" "$target"
done
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gh release download "v$version" --pattern 'prom-*' --dir "$tmp"
cp dist/prom-"$version"-*-apple-darwin.tar.gz "$tmp"/
(cd "$tmp" && shasum -a 256 prom-* > SHA256SUMS)
gh release upload "v$version" "$tmp"/prom-"$version"-*-apple-darwin.tar.gz "$tmp"/SHA256SUMS --clobber
cat "$tmp"/SHA256SUMS
