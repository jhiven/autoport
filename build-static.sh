#!/bin/sh
# Static release builds: the agent for an ARM64 server, the client for an x86_64 computer.
set -eu
cd "$(dirname "$0")"
cargo build --release --locked --target aarch64-unknown-linux-musl -p autoport-agent
cargo build --release --locked --target x86_64-unknown-linux-musl -p autoport
ls -l target/aarch64-unknown-linux-musl/release/autoport-agent \
      target/x86_64-unknown-linux-musl/release/autoport
