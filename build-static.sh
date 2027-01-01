#!/bin/sh
# Builds static programs for 64-bit ARM and x86 Linux into dist/. The names end like `uname -m`.
set -eu
cd "$(dirname "$0")"
mkdir -p dist
for arch in aarch64 x86_64; do
    cargo build --release --locked --target "$arch-unknown-linux-musl" -p autoport -p autoport-agent
    for program in autoport autoport-agent; do
        cp "${CARGO_TARGET_DIR:-target}/$arch-unknown-linux-musl/release/$program" "dist/$program-$arch"
    done
done
ls -l dist
