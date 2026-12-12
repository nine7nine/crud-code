#!/bin/sh
# Every check, in order: formatting, lints (warnings are errors), the tests, then the tests again
# under AddressSanitizer with leak checking (nightly, with rust-src for -Zbuild-std).
# SKIP_ASAN=1 skips the last; it rebuilds the standard library, so the first run takes a while.
set -eu
cd "$(dirname "$0")/.."
echo "== rustfmt"
cargo fmt --check
echo "== clippy"
cargo clippy --all-targets -- -D warnings
echo "== tests"
cargo test --quiet
if [ "${SKIP_ASAN:-0}" != 1 ]; then
    echo "== tests under AddressSanitizer"
    RUSTFLAGS="-Zsanitizer=address" ASAN_OPTIONS="detect_leaks=1:abort_on_error=1" \
        cargo +nightly test --quiet -Zbuild-std --target x86_64-unknown-linux-gnu --target-dir target/asan
fi
echo "== all good"
