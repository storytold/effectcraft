#!/usr/bin/env bash
# One `test <k>/<N>` leg of a gate whose tests the `build (<os>)` job built once into a nextest
# archive (ci.yml's `deep-build`; `cargo xtask ci --archive`, docs/testing.md). The leg builds
# nothing and compiles no xtask: it only runs the archive. Legs 1 to N-1 split the archive's nextest
# tests (`slice:K/(N-1)`), and leg N runs the GPU library suite in one process, as the last leg of
# `cargo xtask ci --tests --shard N/N` does. The build job runs the rest from its build: the
# translation report, the doctests and red-check (`cargo xtask ci --after-archive`).
#
# The archive holds only the test binaries the gate runs (the affected packages' on a pull request),
# so the filter here is xtask's without a package list: `GPU_SUITE` and `NOT_GPU` in
# xtask/src/main.rs, which a test keeps equal to `gpu` and `not_gpu` below. The nextest profile
# comes from the job's environment (NEXTEST_PROFILE=ci-retry on pull requests).
#
# Needs NEXTEST_ARCHIVE_FILE, GATE_SHARD and GATE_SHARDS (gate.yml), cargo-nextest (gate-setup
# installs the same version on the build job and the legs) and jq; run from the repository root.
set -euo pipefail

archive=${NEXTEST_ARCHIVE_FILE:?the archive gate.yml downloads}
k=${GATE_SHARD:?this leg, 1..N}
n=${GATE_SHARDS:?the number of legs}
gpu=effectcraft-gpu
not_gpu='not package(effectcraft-gpu)'
# xtask sets it for every test run on CI (ci_required_env): a lost GPU adapter fails the GPU tests.
export EFFECTCRAFT_REQUIRE_GPU="${EFFECTCRAFT_REQUIRE_GPU:-1}"

if [ "$n" -lt 2 ]; then
  echo "::error::an archive gate needs two test legs or more: the last one runs the GPU suite" >&2
  exit 1
fi

if [ "$k" -lt "$n" ]; then
  set -x
  exec cargo-nextest nextest run --archive-file "$archive" --workspace-remap . --no-fail-fast \
    -E "$not_gpu" --partition "slice:$k/$((n - 1))"
fi

# Leg N: the GPU suite's tests share one device, so they run in one libtest process (nextest would
# start a process, and a device, per test), from the package directory, as `cargo test` runs them.
# Every crate whose change picks the archive is one the GPU suite depends on (an xtask test checks
# it), so the archive always holds the suite.
dir=$(mktemp -d "${RUNNER_TEMP:-/tmp}/gpu-suite.XXXXXX")
mkdir "$dir/archive"
cargo-nextest nextest list --archive-file "$archive" --workspace-remap . --extract-to "$dir/archive" \
  --message-format json -E "package(=$gpu) & kind(lib)" > "$dir/gpu-suite.json"
jq -r --arg id "$gpu" '."rust-suites"[$id] // empty | ."binary-path", .cwd' "$dir/gpu-suite.json" > "$dir/gpu-suite.txt"
if ! { read -r binary && read -r cwd; } < "$dir/gpu-suite.txt"; then
  echo "::error::the archive holds no $gpu library tests, so the GPU suite cannot run" >&2
  exit 1
fi
cd "$cwd"
set -x
exec "$binary"
