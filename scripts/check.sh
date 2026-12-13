#!/bin/sh
# Every check, in order: formatting, lints (warnings are errors), the tests, then the tests again
# under AddressSanitizer with leak checking and under ThreadSanitizer (data races: transcripts read
# on several threads, pictures decoded on workers, jobs that report as they go). Both need nightly
# with rust-src (-Zbuild-std: the standard library is checked too).
# SKIP_ASAN=1 / SKIP_TSAN=1 skip them; each rebuilds the standard library, so its first run takes a
# while.
set -eu
cd "$(dirname "$0")/.."
echo "== rustfmt"
cargo fmt --check
echo "== clippy"
cargo clippy --all-targets -- -D warnings
echo "== shaders (the committed SPIR-V is what the sources compile to)"
if command -v glslc >/dev/null && command -v spirv-val >/dev/null; then
    scripts/shaders.sh check
else
    echo "   skipped: no glslc or spirv-val (shaderc, spirv-tools)"
fi
echo "== tests"
cargo test --quiet
if [ "${SKIP_ASAN:-0}" != 1 ]; then
    echo "== tests under AddressSanitizer"
    RUSTFLAGS="-Zsanitizer=address" ASAN_OPTIONS="detect_leaks=1:abort_on_error=1" \
        cargo +nightly test --quiet -Zbuild-std --target x86_64-unknown-linux-gnu --target-dir target/asan
fi
if [ "${SKIP_TSAN:-0}" != 1 ]; then
    echo "== tests under ThreadSanitizer"
    RUSTFLAGS="-Zsanitizer=thread" TSAN_OPTIONS="halt_on_error=1:second_deadlock_stack=1" \
        cargo +nightly test --quiet -Zbuild-std --target x86_64-unknown-linux-gnu --target-dir target/tsan
fi
echo "== all good"
