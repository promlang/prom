#!/bin/sh
# Package release binaries for one target into dist/.
#
#   scripts/package.sh <version> <target>
#
# Expects `cargo build --release --target <target>` to have run already.
# Produces dist/prom-<version>-<target>.tar.gz (.zip for Windows targets),
# holding one top-level folder with the three executables, README.md and
# both license files. Used by .github/workflows/release.yml.
set -eu

if [ $# -ne 2 ]; then
    echo "usage: scripts/package.sh <version> <target>" >&2
    exit 2
fi
version=$1
target=$2

root=$(cd "$(dirname "$0")/.." && pwd)
bin_dir="$root/target/$target/release"
name="prom-$version-$target"
dist="$root/dist"

case "$target" in
    *windows*) exe=.exe ;;
    *) exe= ;;
esac

# Stage inside dist/ and write archives by relative path, so native Windows
# tools (7z) never see an MSYS-style absolute path.
stage="$dist/.stage-$target"
rm -rf "$stage"
mkdir -p "$stage/$name"
trap 'rm -rf "$stage"' EXIT

for bin in prom prom-provider-anthropic prom-provider-claude-code; do
    if [ ! -f "$bin_dir/$bin$exe" ]; then
        echo "error: $bin_dir/$bin$exe not found; build the release first" >&2
        exit 1
    fi
    cp "$bin_dir/$bin$exe" "$stage/$name/"
done
cp "$root/README.md" "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$stage/$name/"

case "$target" in
    *windows*)
        archive="$dist/$name.zip"
        rm -f "$archive"
        if command -v zip >/dev/null 2>&1; then
            (cd "$stage" && zip -qr "../$name.zip" "$name")
        elif command -v 7z >/dev/null 2>&1; then
            (cd "$stage" && 7z a -tzip -bd "../$name.zip" "$name" >/dev/null)
        else
            echo "error: need zip or 7z to make $archive" >&2
            exit 1
        fi
        ;;
    *)
        archive="$dist/$name.tar.gz"
        (cd "$stage" && tar -czf "../$name.tar.gz" "$name")
        ;;
esac

echo "$archive"
