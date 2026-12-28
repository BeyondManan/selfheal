#!/bin/sh
# End-to-end healing-loop test (see e2e.py). Builds release binary if missing.
set -e
cd "$(dirname "$0")/.."
[ -x target/release/selfheal ] || cargo build --release
exec python3 tests/e2e.py "$@"
