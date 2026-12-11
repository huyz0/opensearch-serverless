#!/usr/bin/env bash
# Mutation testing: would the tests notice if the code were wrong?
# Coverage says a line ran; a surviving mutant says no test constrains it.
#
#   scripts/mutants.sh            every mutant in this branch's diff against origin/main
#                                 (run this locally before pushing a large change)
#   scripts/mutants.sh --pr       CI's budgeted run: at most MUTANTS_BUDGET (default 40)
#                                 of the diff's mutants, one shard chosen from the head
#                                 commit, within MUTANTS_TIME (default 7m)
#   scripts/mutants.sh --all      every mutant in the workspace (nightly; slow)
#   scripts/mutants.sh -- ARGS    extra arguments for cargo mutants
#
# In --pr mode a missed mutant fails, including beside the time cap. Running
# out of time with no observed miss only warns, because the nightly sweep
# tests every mutant and the PR's Evidence names the local diff run. See docs/ci.md.
#
# Caveat (from pstore): the diff mode mutates the code under test only, so a
# change to tests alone yields no mutants. The full run covers that.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
. scripts/lib/py.sh
if ! cargo mutants --version >/dev/null 2>&1; then
  echo "mutants: cargo-mutants is not installed: cargo install cargo-mutants --locked" >&2
  exit 1
fi
# Tests run under nextest when it is installed: every test is its own process
# spread across the cores, where `cargo test` runs a crate's test binaries one
# after another. Measured on oss-node (520 tests, 4 cores): 48 s against 27 s,
# the longest single test (18 s) being the floor. Doctests are not run by it;
# the PR's tests step runs them.
test_tool=()
if cargo nextest --version >/dev/null 2>&1; then test_tool=(--test-tool nextest); fi
# A test timeout auto-set from a cached baseline can be a few seconds, which a
# suite of socket tests with 5 s call deadlines outlasts when a mutant makes
# every call wait for its deadline: such a mutant is caught, not hung.
common=(--workspace --all-features --exclude 'crates/*/src/main.rs' --timeout-multiplier 3 --minimum-test-timeout 60 "${test_tool[@]}")
# MUTANTS_IN_PLACE=1 (CI's disposable runner) mutates the working tree itself,
# so the build the tests step left in target/ is reused instead of rebuilt in a
# copy, and skips the unmutated baseline, which that step already ran green.
# Measured on one shard of 11 mutants: 108 s in a copy, 48 s in place.
# Never set it on a checkout with uncommitted work.
# MUTANTS_BASELINE=run keeps a baseline (the nightly shards have no tests step
# before them). Under nextest it is run here, with each failing test retried
# twice, and cargo-mutants is told to skip its own and given the timeout it
# would have set (three times the baseline's test time, at least 60 s). The
# baseline runs the whole workspace's 7,700 tests 16 at a time, and one flaky
# test in it left a lane with nothing tested: two of eight lanes on each of
# the nightlies of 30 Nov and 1 Dec (h3_idle, bucket_cost, writer_merge_push
# twice). A mutant's tests are not retried: a flaky failure there counts the
# mutant caught, as it did before.
# A test that passed only on a retry is named in a warning, so a flake the
# retry hides still shows on the run's summary.
baseline_seconds() {
  if ! cargo nextest run --workspace --all-features --no-run >&2; then
    echo "::error::mutants: the unmutated tree does not build, so no mutants were tested" >&2
    return 1
  fi
  local start log rc=0
  log="$(mktemp)"
  start=$(date +%s)
  cargo nextest run --workspace --all-features --retries 2 --no-fail-fast 2>&1 | tee "$log" >&2 || rc=$?
  local secs=$(($(date +%s) - start))
  grep -a 'FLAKY' "$log" | sed 's/\x1b\[[0-9;]*m//g' | sort -u | while read -r line; do
    echo "::warning::mutants: flaky in the baseline: $line" >&2
  done || true
  rm -f "$log"
  if [ "$rc" -ne 0 ]; then
    echo "::error::mutants: the unmutated baseline failed a test three times running, so no mutants were tested" >&2
    return 1
  fi
  echo "$secs"
}
if [ "${MUTANTS_IN_PLACE:-}" = "1" ]; then
  if [ "${MUTANTS_BASELINE:-skip}" = "run" ] && [ "${#test_tool[@]}" -gt 0 ]; then
    echo "mutants: unmutated baseline, failing tests retried twice" >&2
    secs=$(baseline_seconds) || exit 4
    timeout=$((secs * 3 > 60 ? secs * 3 : 60))
    echo "mutants: baseline tests took ${secs}s; each mutant's tests get ${timeout}s"
    common=(--workspace --all-features --exclude 'crates/*/src/main.rs' --in-place --baseline skip --timeout "$timeout" "${test_tool[@]}")
  elif [ "${MUTANTS_BASELINE:-skip}" = "run" ]; then
    common+=(--in-place)
  else
    common=(--workspace --all-features --exclude 'crates/*/src/main.rs' --in-place --baseline skip --timeout 60 "${test_tool[@]}")
  fi
fi
# cargo-mutants exits 3 when some mutants timed out, and it does so even when
# others were missed (a nightly lane with 27 missed and 4 timed out exited 3,
# and its job went green). A mutant that hangs the tests is detected by them,
# so a timeout alone counts as caught; a timeout beside a miss is still a miss
# (mutants.out/missed.txt is not empty), and exits 2.
settle() {
  local rc=$1
  local outcomes=${2:-mutants.out}
  if [ "$rc" -eq 3 ]; then
    echo "::warning::mutants: some mutants timed out; a mutant that hangs the tests is detected"
    if [ -s "$outcomes/missed.txt" ]; then
      echo "::error::mutants: missed mutants (see MISSED above) beside the timeouts"
      return 2
    fi
    return 0
  fi
  return "$rc"
}
run_mutants() {
  local rc=0
  cargo mutants "$@" || rc=$?
  settle "$rc"
}
if [ "${1:-}" = "--all" ]; then
  shift
  run_mutants "${common[@]}" "$@"
  exit $?
fi
mode=diff
if [ "${1:-}" = "--pr" ]; then mode=pr; shift; fi
[ "${1:-}" = "--" ] && shift

base="${MUTANTS_BASE:-origin/main}"
diff_file="$(mktemp)"
trap 'rm -f "$diff_file"' EXIT
git diff "$base"...HEAD -- '*.rs' > "$diff_file"
if [ ! -s "$diff_file" ]; then
  echo "mutants: no Rust changes against $base"
  exit 0
fi
if [ "$mode" = diff ]; then
  run_mutants "${common[@]}" --in-diff "$diff_file" "$@"
  exit $?
fi

count=$(cargo mutants "${common[@]}" --in-diff "$diff_file" --list | grep -c . || true)
shard=$(py scripts/mutants-plan.py "$count" "${MUTANTS_BUDGET:-40}" "$(git rev-parse --short=12 HEAD)")
if [ -z "$shard" ]; then
  echo "mutants: no mutants in the diff"
  exit 0
fi
echo "mutants: $count in the diff; testing shard $shard (budget ${MUTANTS_BUDGET:-40})"
# A cap can interrupt cargo-mutants before it rotates its old output. Own a
# fresh output directory so neither the summary nor the verdict reads stale
# results, including when CARGO_MUTANTS_OUTPUT names a previous run.
output=$(mktemp -d "${TMPDIR:-/tmp}/oss-mutants.XXXXXX")
outcomes="$output/mutants.out"
echo "mutants: this run's outcomes: $outcomes"
rc=0
timeout "${MUTANTS_TIME:-7m}" cargo mutants "${common[@]}" --in-diff "$diff_file" --shard "$shard" --output "$output" "$@" || rc=$?
# How far the shard got, so a run that hit its time limit says how much of the
# diff it tested (cargo-mutants lists each outcome as it finishes).
tested=0
for outcome in caught missed timeout unviable; do
  n=$(grep -c . "$outcomes/$outcome.txt" 2>/dev/null || true)
  echo "mutants: $outcome ${n:-0}"
  tested=$((tested + ${n:-0}))
done
echo "mutants: tested $tested of $count in the diff (shard $shard)"
if [ "$rc" -eq 3 ]; then settle 3 "$outcomes" && rc=0 || rc=$?; fi
if [ "$rc" -eq 124 ]; then
  if [ -s "$outcomes/missed.txt" ]; then
    echo "::error::mutants: missed mutants (see MISSED above) before the shard's time cap"
    exit 2
  fi
  echo "::warning::mutants: shard $shard ran out of time; the nightly sweep covers every mutant"
  exit 0
fi
exit "$rc"
