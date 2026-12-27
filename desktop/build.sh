#!/bin/sh
# Builds Midas.app with the midas program inside: desktop/target/release/bundle/macos/Midas.app
set -eu
cd "$(dirname "$0")"
unset CARGO_TARGET_DIR
host=$(rustc -vV | sed -n 's/^host: //p')
cargo build --release --locked --manifest-path ../backend/Cargo.toml --bin midas
mkdir -p binaries
cp ../backend/target/release/midas "binaries/midas-$host"
npx --yes @tauri-apps/cli@2 build --config tauri.bundle.conf.json "$@"
