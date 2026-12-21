#!/usr/bin/env bash
set -euo pipefail

if [[ $(dpkg --print-architecture) != amd64 || ! -f rust-toolchain.toml || ! -f Cargo.lock ]]; then
    echo 'Run from the workspace root on Ubuntu 24.04 amd64.' >&2
    exit 1
fi

# Build in a fresh directory so the bundle never picks up existing Cargo credentials.
mkdir -m 700 -- "${1:?Usage: tools/prepare-offline.sh NEW_DIRECTORY}"
bundle=$(realpath -- "$1")
(
    cd "$bundle"
    # The -dev symlinks need their matching runtime packages outside /usr.
    apt-get download rustup libudev-dev libudev1 libdbus-1-dev libdbus-1-3 \
        libfontconfig-dev libfontconfig1 libfreetype-dev libfreetype6 \
        libpng-dev libpng16-16t64 libbrotli-dev libbrotli1 \
        zlib1g-dev zlib1g libexpat1-dev libexpat1 \
        libxkbcommon-dev libxkbcommon0 libxkbcommon-x11-dev libxkbcommon-x11-0 \
        libxcb1-dev libxcb1 libxcb-xkb-dev libxcb-xkb1 \
        libxau-dev libxau6 libxdmcp-dev libxdmcp6 x11proto-dev
    for package in *.deb; do
        dpkg-deb --extract "$package" .
        rm -- "$package"
    done
)

export PATH="$bundle/usr/bin:$PATH"
export RUSTUP_HOME="$bundle/rustup" CARGO_HOME="$bundle/cargo"
unset RUSTUP_TOOLCHAIN
rustup show active-toolchain
cargo fetch --locked
# Cargo can unpack the checked archives again offline.
rm -r -- "$CARGO_HOME/registry/src"
cp rust-toolchain.toml "$bundle/"
cp tools/run-offline.sh "$bundle/run"
