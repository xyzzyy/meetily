#!/usr/bin/env bash
# Builds the Rust baseline and the Blood port, runs them in turn, and prints median times.
#   bench/run.sh [ROUNDS] [CASE_PREFIX]     CASE_PREFIX "long" times 30 min and 2 h meetings.
# Needs cargo and blood on PATH. Set OUT to keep build output and raw results somewhere else.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
rounds="${1:-5}" only="${2:-}" out="${OUT:-${TMPDIR:-/tmp}/meetily-bench}"
mkdir -p "$out"

# Built on its own: in the workspace, Blood also wants the window's graphics libraries.
rm -rf "${out:?}/core"
mkdir "$out/core"
cp -r package.blood audio summary bench "$out/core/"
rm -rf "$out/core/bench/rust_baseline"
(cd "$out/core" && blood build meetily.bench.main -o "$out/blood")
(
  cd bench/rust_baseline
  # As the app ships: the default release profile for any x86-64 CPU.
  CARGO_TARGET_DIR="$out/shipped" cargo build --release --quiet
  # Blood targets x86-64-v3 by default, so this gives Rust the same instructions. On Apple Silicon
  # both target the M1.
  cpu=x86-64-v3
  if [ "$(uname -sm)" = "Darwin arm64" ]; then cpu=apple-m1; fi
  CARGO_TARGET_DIR="$out/v3" RUSTFLAGS="-C target-cpu=$cpu" cargo build --release --quiet
) 2> >(grep -v '^warning' >&2 || true)

: > "$out/results.tsv"
for _ in $(seq "$rounds"); do
  for who in shipped v3 blood; do
    if [ "$who" = blood ]; then exe="$out/blood"; else exe="$out/$who/release/meetily-rust-baseline"; fi
    "$exe" $only | sed "s/^/$who\t/" >> "$out/results.tsv"
  done
done
python3 -I bench/table.py "$out/results.tsv"
