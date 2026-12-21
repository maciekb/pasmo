#!/usr/bin/env bash
set -euo pipefail

bundle=$(dirname "$(realpath -- "$0")")
if ! cmp -s rust-toolchain.toml "$bundle/rust-toolchain.toml"; then
    echo 'Run from the workspace root with a matching offline toolchain.' >&2
    exit 1
fi

export RUSTUP_HOME="$bundle/rustup" CARGO_HOME="$bundle/cargo"
unset RUSTUP_TOOLCHAIN
export PATH="$bundle/usr/bin:$PATH" CARGO_NET_OFFLINE=true
lib="$bundle/usr/lib/x86_64-linux-gnu"
unset PKG_CONFIG_PATH
export PKG_CONFIG_LIBDIR="$lib/pkgconfig:$bundle/usr/share/pkgconfig"
export PKG_CONFIG_SYSROOT_DIR="$bundle"
# hidapi probes libudev but does not pass its include directory to the C compiler.
export CPATH="$bundle/usr/include${CPATH:+:$CPATH}"
export LIBRARY_PATH="$lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
export LD_LIBRARY_PATH="$lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$@"
