#!/bin/sh
# Tests the interface by driving its window against a simulated phone. Windows appear briefly; no phone is used.
# Arguments go to the test runner, for example: ./test-app.sh space
set -e
cd "$(dirname "$0")"
PATH="$HOME/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin:$PATH"
# The simulated phone's clock is in UTC.
export CARGO_PROFILE_DEV_DEBUG=0 TZ=UTC
exec cargo test -p quayload --target-dir target/app --features testing "$@"
