#!/bin/sh
# Install prom: https://promlang.dev
#
#   curl -fsSL https://promlang.dev/install.sh | sh
#
# Downloads the latest release of prom for this computer from GitHub,
# checks its SHA-256 checksum, and puts `prom` and its AI providers in
# ~/.prom/bin. Nothing is installed anywhere else, and sudo is never used.
#
# Settings (environment variables):
#   PROM_HOME           install into $PROM_HOME/bin instead of ~/.prom/bin
#   PROM_VERSION        install this version (for example 0.1.0) instead of the latest
#   PROM_INSTALL_FROM   take the release files (archives and SHA256SUMS) from this
#                       directory or URL instead of GitHub; for testing a release
#
# To uninstall, delete ~/.prom (or $PROM_HOME).

set -eu

REPO="promlang/prom"
BINARIES="prom prom-provider-anthropic prom-provider-claude-code"

say() {
    printf 'prom-install: %s\n' "$1"
}

fail() {
    printf 'prom-install: error: %s\n' "$1" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || fail "this installer needs '$1', which was not found"
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)

    case "$arch" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) fail "no prom build for the $arch processor yet; build from source: https://github.com/$REPO" ;;
    esac

    case "$os" in
        Darwin)
            # A shell running under Rosetta reports x86_64 on Apple silicon;
            # the native build is the better choice there.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
                arch=aarch64
            fi
            echo "$arch-apple-darwin"
            ;;
        Linux)
            echo "$arch-unknown-linux-musl"
            ;;
        MINGW* | MSYS* | CYGWIN* | Windows_NT)
            fail "on Windows, run this in PowerShell instead: irm https://promlang.dev/install.ps1 | iex"
            ;;
        *)
            fail "no prom build for $os yet; build from source: https://github.com/$REPO"
            ;;
    esac
}

# fetch <url-or-path> <destination file>
fetch() {
    case "$1" in
        http://* | https://*)
            # Only HTTPS, unless PROM_INSTALL_FROM itself names a plain
            # http:// server (a local test server, for example).
            case "$1" in
                https://*) curl_proto='=https' wget_https=--https-only ;;
                *) curl_proto='=http,https' wget_https= ;;
            esac
            if command -v curl >/dev/null 2>&1; then
                curl --proto "$curl_proto" --tlsv1.2 -fsSL "$1" -o "$2" || return 1
            elif command -v wget >/dev/null 2>&1; then
                # BusyBox wget (Alpine) has no --https-only.
                if ! wget --help 2>&1 | grep -q -- --https-only; then
                    wget_https=
                fi
                # shellcheck disable=SC2086
                wget -q $wget_https -O "$2" "$1" || return 1
            else
                fail "this installer needs curl or wget to download prom"
            fi
            ;;
        *)
            [ -f "$1" ] || return 1
            cp "$1" "$2"
            ;;
    esac
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$1" | sed 's/^.*= *//'
    else
        fail "this installer needs sha256sum, shasum, or openssl to check the download"
    fi
}

main() {
    need uname
    need tar
    need mktemp

    target=$(detect_target)

    if [ -n "${PROM_INSTALL_FROM:-}" ]; then
        base=${PROM_INSTALL_FROM%/}
    elif [ -n "${PROM_VERSION:-}" ]; then
        base="https://github.com/$REPO/releases/download/v${PROM_VERSION#v}"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi

    install_dir="${PROM_HOME:-$HOME/.prom}/bin"

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 130' INT TERM

    fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" ||
        fail "could not download $base/SHA256SUMS (check the version and your connection)"

    # The checksum list names every archive of the release; pick ours.
    line=$(grep -E "[[:space:]]\*?prom-[^[:space:]]+-$target\.tar\.gz\$" "$tmp/SHA256SUMS" | head -n 1 || true)
    [ -n "$line" ] || fail "this release has no build for $target"
    expected=$(echo "$line" | cut -d ' ' -f 1)
    archive=$(echo "$line" | sed 's/^[^[:space:]]*[[:space:]]*\*\{0,1\}//')
    name=${archive%.tar.gz}
    version=${name#prom-}
    version=${version%-"$target"}

    say "downloading prom $version for $target"
    fetch "$base/$archive" "$tmp/$archive" || fail "could not download $base/$archive"

    actual=$(sha256_of "$tmp/$archive")
    if [ "$actual" != "$expected" ]; then
        fail "checksum mismatch for $archive (expected $expected, got $actual); nothing was installed"
    fi

    tar -xzf "$tmp/$archive" -C "$tmp" || fail "could not unpack $archive"
    for bin in $BINARIES; do
        [ -f "$tmp/$name/$bin" ] || fail "$archive is missing $bin; nothing was installed"
    done

    mkdir -p "$install_dir" || fail "could not create $install_dir"
    for bin in $BINARIES; do
        # Copy then rename, so a running prom is never left half-written.
        if ! { cp "$tmp/$name/$bin" "$install_dir/.$bin.new" &&
            chmod 755 "$install_dir/.$bin.new" &&
            mv -f "$install_dir/.$bin.new" "$install_dir/$bin"; }; then
            rm -f "$install_dir/.$bin.new"
            fail "could not write $install_dir/$bin"
        fi
    done

    say "installed prom $version in $install_dir"

    case ":${PATH:-}:" in
        *":$install_dir:"*)
            say "run 'prom --help' to get started"
            ;;
        *)
            case "${SHELL:-}" in
                */zsh) profile="$HOME/.zshrc" ;;
                */bash) profile="$HOME/.bashrc" ;;
                */fish) profile="" ;;
                *) profile="$HOME/.profile" ;;
            esac
            if [ -z "$profile" ]; then
                say "to use prom, run: fish_add_path \"$install_dir\""
            else
                say "to use prom, add it to your PATH: echo 'export PATH=\"$install_dir:\$PATH\"' >> $profile"
            fi
            ;;
    esac
}

main "$@"
