#!/usr/bin/env bash
# Tests under cargo-llvm-cov with every feature on, so every role's code is
# measured. Binary entry points (`main.rs`) are wiring only and excluded: no
# test can run them, and counting them at 0% made pstore's floor red on every
# push. Extra arguments go to `cargo llvm-cov`, e.g.
#   scripts/coverage.sh --fail-under-lines 95
#   scripts/coverage.sh --summary-only        # per-file view
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if ! cargo llvm-cov --version >/dev/null 2>&1; then
  echo "coverage: cargo-llvm-cov is not installed: cargo install cargo-llvm-cov --locked" >&2
  exit 1
fi
# Under nextest every test is its own process, the way the suites run in CI. The
# nightly's coverage run of `cargo test` failed 450 of the node's 969 server
# tests within a minute and then lost its runner (nightly 46743471786); the
# cause was not established, and one process per test rules out state shared
# between tests. Doctests are not run by nextest: the PR's tests step has them.
runner=(llvm-cov)
# Instrumented tests use more memory and time than plain ones, and nextest's
# config runs 16 at a time (most tests wait): on the 4-core, 16 GB runner the
# coverage run is held to one test a core.
if cargo nextest --version >/dev/null 2>&1; then runner=(llvm-cov nextest --test-threads 4); fi
exec cargo "${runner[@]}" --workspace --all-features \
  --ignore-filename-regex '(^|[/\])src[/\]main\.rs$' "$@"
