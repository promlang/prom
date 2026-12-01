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
    cargo build --release --locked --workspace --target "$target"
    scripts/package.sh "$version" "$target"
done
tmp=$(mktemp -d)
gh release download "v$version" --pattern 'prom-*' --dir "$tmp"
cp dist/prom-"$version"-*-apple-darwin.tar.gz "$tmp"/
(cd "$tmp" && shasum -a 256 prom-* > SHA256SUMS)
gh release upload "v$version" "$tmp"/prom-"$version"-*-apple-darwin.tar.gz "$tmp"/SHA256SUMS --clobber
cat "$tmp"/SHA256SUMS
