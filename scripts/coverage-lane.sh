#!/usr/bin/env bash
# The coverage lane of the nightly and of the main coverage runs: every test
# under coverage (scripts/coverage.sh) with no stop at the first failure, then
# always a report, so a failing or flaky test still leaves a number. Writes
# target/coverage/{summary.json,lcov.info} and checks the workspace and crate
# floors (scripts/coverage-floors.py). Fails when a test failed or a floor is
# not met.
set -uo pipefail
cd "$(dirname "$0")/.."
out=target/coverage
mkdir -p "$out"
scripts/coverage.sh --locked --no-fail-fast --no-report
tests=$?
ignore='(^|[/\])src[/\]main\.rs$'
cargo llvm-cov report --ignore-filename-regex "$ignore" --json --summary-only --output-path "$out/summary.json" || exit 1
cargo llvm-cov report --ignore-filename-regex "$ignore" --lcov --output-path "$out/lcov.info" || exit 1
python3 scripts/coverage-floors.py "$out/summary.json"
floors=$?
if [ "$tests" -ne 0 ]; then echo "coverage: a test failed (exit $tests); the numbers above still count" >&2; fi
[ "$tests" -eq 0 ] && [ "$floors" -eq 0 ]
