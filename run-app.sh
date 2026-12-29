#!/bin/sh
# Runs the interface with rustup's Rust 1.100, which gpui needs. Arguments go to the app.
# FEATURES=testing adds --virtual <folder>.
set -e
cd "$(dirname "$0")"
PATH="$HOME/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin:$PATH"
# Optimised, because the space map draws thousands of tiles. The first build takes a few minutes.
exec cargo run -q --release -p quayload --target-dir target/app ${FEATURES:+--features "$FEATURES"} -- "$@"
