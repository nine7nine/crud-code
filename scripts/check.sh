#!/bin/sh
# The checks, in order: formatting, lints (warnings are errors), the shaders, the tests.
# --sanitizers, for larger changes (unsafe and C calls, threads, what the host shares): then the
# tests again under AddressSanitizer with leak checking and under ThreadSanitizer (data races:
# transcripts read on several threads, pictures decoded on workers, jobs that report as they go).
# Both need nightly with rust-src (-Zbuild-std: the standard library is checked too) and build in
# target/asan and target/tsan, several GB each: removed when done, stopped or not (the runs are
# occasional, and the drive is small).
set -eu
cd "$(dirname "$0")/.."
case "${1:-}" in
--sanitizers) sanitizers=1 ;;
"") sanitizers=0 ;;
*) echo "usage: scripts/check.sh [--sanitizers]" >&2; exit 2 ;;
esac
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
if [ $sanitizers = 1 ]; then
    trap 'rm -rf -- target/asan target/tsan' EXIT
    trap 'exit 1' INT TERM HUP
    # Tests that time something (a first frame's budget, the project card's wait) run several
    # times slower under the sanitizers: left to the run above.
    timed="--skip resizing_keeps_the_top_line_and_catches_up_later --skip project_memorys_card_comes_at_the_first_prompt"
    echo "== tests under AddressSanitizer"
    RUSTFLAGS="-Zsanitizer=address" ASAN_OPTIONS="detect_leaks=1:abort_on_error=1" \
        cargo +nightly test --quiet -Zbuild-std --target x86_64-unknown-linux-gnu --target-dir target/asan -- $timed
    echo "== tests under ThreadSanitizer"
    RUSTFLAGS="-Zsanitizer=thread" TSAN_OPTIONS="halt_on_error=1:second_deadlock_stack=1" \
        cargo +nightly test --quiet -Zbuild-std --target x86_64-unknown-linux-gnu --target-dir target/tsan -- $timed
fi
echo "== all good"
