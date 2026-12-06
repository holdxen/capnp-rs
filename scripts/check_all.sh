#!/bin/bash
# Runs the check suite on this fork: builds, tests (debug and release), the feature
# combinations from upstream CI minus the two features the fork removed
# (sync_reader, unaligned), and the benchmark.
# Usage: check_all.sh [SRC_DIR] [OUT_DIR]
set -u

SRC=${1:-/Users/zhouguiqing/Documents/Code/Rust/capnproto-rust}
OUT=${2:-/tmp/fork-baseline}
mkdir -p "$OUT"
cd "$SRC" || exit 1
: > "$OUT/summary.txt"

step() {
  # step <workdir> <name> <command...>
  local dir="$1" name="$2"
  shift 2
  local start end rc pass bad
  start=$(date +%s)
  (cd "$dir" && "$@") > "$OUT/$name.log" 2>&1
  rc=$?
  end=$(date +%s)
  pass=$(grep -c '^test result: ok' "$OUT/$name.log")
  bad=$(grep -cE '^test result: FAILED|^error(\[|:)|panicked at' "$OUT/$name.log")
  echo "$name rc=$rc $((end - start))s ok_results=$pass bad_lines=$bad" >> "$OUT/summary.txt"
}

git log --oneline -1 > "$OUT/commit.txt"
rustc --version >> "$OUT/commit.txt" 2>&1
cargo --version >> "$OUT/commit.txt" 2>&1

step "$SRC" build-debug cargo build --workspace
step "$SRC" test-debug cargo test --workspace
step "$SRC" addressbook sh -c './target/debug/addressbook write | ./target/debug/addressbook read'

step "$SRC/capnp" test-nodefault cargo test --no-default-features
step "$SRC/capnp" test-nodefault-alloc cargo test --no-default-features --features alloc
step "$SRC/capnp" test-nodefault-std cargo test --no-default-features --features std

# `nostd` is a member of the workspace, so `test-debug` covers it. `no_alloc`
# deliberately has its own `[workspace]` so that feature unification cannot enable
# `std` behind it; it has to be built by manifest path.
step "$SRC" test-no-alloc cargo test --manifest-path capnp/tests/no_alloc/Cargo.toml

# The safety contract from CI, runnable locally too.
step "$SRC" safety-contract bash scripts/safety_contract.sh
# The differential tests against upstream's runtime.
step "$SRC" diff-tests cargo test -p capnp-diff

step "$SRC" build-release cargo build --workspace --release
step "$SRC" test-release cargo test --workspace --release
# Runs last, so the timing numbers are not disturbed by compilation in this script.
step "$SRC" benchmark ./target/release/run_all_benchmarks target/release/benchmark

echo "DONE" >> "$OUT/summary.txt"
