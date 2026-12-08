# Mutation failure feedback

This experiment changes the order in which mutation tests run. It does not
select fewer tests, shorten a timeout or reuse a previous result. The normal
local gate and hosted qualification retain their existing profiles. The
mutation wrapper selects the `mutants` nextest profile only when nextest is
available and no profile was explicitly supplied; the Cargo fallback retains
its original behavior.

## Measured counterexample

The diagnostic source is reviewed head `7e4117c04f0f65b80db46970622a449805a2d19b`
from the janitor-stop fix. Its real worker calls `wait_for_stop_or_tick`.
Replacing that wait with `false` prevents shutdown from honoring the stop:
an earlier compatibility test can hang in node destruction, while the direct
stop assertion detects the same defect immediately. The generated replacement
has source SHA256 `2763a3569080f307120892a4887d716b71da238b78315410f0d6e62883bac067`.
It was used only as a diagnostic. The original source was restored and its
five unit checks passed again; generated node and dependent compatibility
artifacts were then removed so no mutation binaries remained for reuse.

An existing cargo-mutants 27.1.0 whole-workspace run spent 195.736 s building
this mutant and 703.086 s testing it. It was caught by existing 600 s per-test
timeouts; the exact compiled mutant also failed the direct stop assertion in
0.01 s. This difference motivated a scheduling experiment rather than removing
the real compatibility or shutdown tests.

The experiment uses one compiled artifact and an external copy of the existing
nextest configuration. The only added override is `kind(lib)` with priority
100, under a separate `mutants` profile. Nextest's [priorities](https://nexte.st/docs/configuration/test-priorities/)
change order, not selection. The default profile, test groups and exclusive
whole-pool requirements remain inherited. No dependency between tests is added.

The fresh default-order control took 706.907 s in nextest (710.159 s complete
command wall; 2618.063 s combined user/system CPU). It caught the defect through
16 existing 600 s timeouts: 772 cases passed, 16 timed out and native fail-fast
left 8996 unrun. The mutated source, configuration and compiled unit binary
hashes matched before and after that control. This reproduces the earlier
703.086 s observation without changing a deadline.

The real wrapper's fresh unmutated baseline then passed all 9784 selected
tests in 332.944 s, with 96 existing skips. Its existing two-retry policy was
used by the fanout-setting case and the percolate zero-byte case. The latter
observed `(0 requests, 13 bytes)` instead of `(0, 0)`, then passed on retry;
the cause remains unresolved. This is retry-qualified evidence, not a pristine
baseline, and no byte tolerance or assertion changed.

That wrapper completed the targeted mutant's build in 197.897 s and its test
phase in 31.767 s, recording one caught and no missed/timed-out mutants. The
enclosing command reported an unexplained status 1, so that command is not
counted as a green wrapper qualification. A subsequent traced PR-path run,
using automatic profile selection after the same-session baseline, returned
0 and caught the targeted mutant in 31.152 s after a 187.335 s build. It retained
the seven-minute shard cap and normal 60 s mutation-test limit. Its one targeted
case out of three generated mutants is diagnostic evidence, not whole-diff
qualification. Separate real-tool disposable-crate checks returned 0 for a
caught mutant and 2 for a missed mutant, with the child reporting profile
`mutants` in each case.

The two complete JSON test listings were identical: 9880 cases across 511
binaries, including the same 96 ignored cases, giving 9784 selected tests.
The canonical listing SHA256 was
`4afc11a5ad1fb633402027628fdcf6379659f10fda3f1a0448af7db74a338c1b`.
The complete group listings were also identical, SHA256
`5aba32bd1bb4484d890ce5bbe9f11bd180b8e27167c2fbd82c448935d2ecb5a9`.

Three unit-first trials ended in 26.273, 28.128 and 27.701 s. Each caught the
same stop assertion in 0.008–0.014 s and exited 100. Their complete command walls
were 30.422, 34.220 and 32.040 s; combined user/system CPU was 77.614, 85.665
and 83.575 s. These are failing runs: native fail-fast leaves tests unrun, as
before. Already running anomaly unit cases finished after the failure, setting
the roughly 26–28 s floor. No immediate cancellation or deadline change was used.

Compilation is separate: the diagnostic rebuild took 245.246 s wall and
954.005 s combined user/system CPU. Subsequent timing comparisons use the same
binary. The host is Linux x86-64 with a 4-CPU quota, 16 GiB memory and 32 GiB
filesystem; Rust 1.97.1, nextest 0.9.152, all workspace features, x86-64-v3,
debug info disabled, test symbols stripped and incremental compilation off.
These are non-instrumented mutation-test artifacts. Toolchain/dependency caches
already existed; no cold-setup or cache improvement is claimed.
Cluster traffic used the in-process S3 emulator. These shared-Cloud observations
are provisional and are not production latency measurements.

## Lower-ranked alternatives

- Removing the ISM fixture's three-second startup wait did not establish a
  useful gain. Three original case walls were 20.893/20.859/20.786 s; revised
  walls were 20.618/20.908/20.701 s. Phase probes showed earlier membership
  readiness followed by a longer wait for the next real ISM state. The ranges
  overlap. All probe edits were restored; the original caller passed again in
  20.685 s. The eight-second negative observation and all transition/failure
  deadlines remain unchanged.
- The real commit-cost p99 case passed three fresh isolated runs in
  41.313/41.543/41.542 s, with staging/off p99 ratios
  0.950/0.992/1.006 and logged/off ratios 0.963/0.993/0.997. Its matched
  successful full-run wall was 41.407 s. Earlier full runs failed the unchanged
  5% assertion. These passes do not explain those failures or establish their
  frequency. Keep the real latency signal and request/byte budgets; a mocked
  latency would not preserve that oracle.
- Plugin-memory readiness and ISM negative windows require an acknowledged
  observation before replacing their sleeps. HTTP readiness alone does not
  prove every plugin loop applied its configuration or an index stayed in its
  prior state. Retain the real multi-node, persistence, failure, allocation and
  S3-cost checks described in [the candidate ranking](test-feedback-measurements.md).

## Contributor commands and limits

Use the existing `scripts/mutants.sh` commands in [CI](ci.md). An explicit
`NEXTEST_PROFILE=default` retains default ordering for a controlled comparison;
an explicit profile always wins. The positive full-scope run must still test
every selected case. A caught mutant only proves that at least one test detected
that mutation; it does not mean the remaining tests ran or the required full
gate passed. Incomplete budgeted runs are not complete mutation evidence.

The per-test timeout, seven-minute PR shard cap, shard size/selection, baseline,
retries, coverage floor, capabilities and required reviews remain unchanged.
No full-suite success-path, cold-cache or cross-platform speedup is claimed.

`dev-feedback-test.py`, run through the normal tree checks, exercises 14 bounded
command-fixture cases: installed/missing nextest, default/explicit/custom/empty
profile values and successful/missed-mutation statuses. It preserves the exact
Cargo argument list, without running a Rust build or invoking the full gate.
The default-selection case failed before the wrapper change and passed after.
