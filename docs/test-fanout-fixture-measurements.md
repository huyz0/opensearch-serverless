# Exact fanout defaults without a timing equality

The first full qualification attempt for the model-test change, on `a9c20521426740495fa67e315b677e2a9083299f`, failed in the unchanged fanout-default fixture. It spent 731 s, passed 4536 tests and failed one, leaving 5245 unrun. The assertion reported `unset is not 16: 17 against 18`. Isolated instrumented probes then passed twice and failed once with the reverse depths, `18 against 17`. These are failed diagnostics, not qualification.

`Rounds` measures an upper bound from calls started and finished across threads. Its fixed 20 ms delay helps calls overlap; it does not make two searches at the same width produce identical observed depths. Exact round-depth equality was therefore an unreliable proxy for an exact configuration value.

## Oracles retained at the appropriate levels

The new unit test constructs the real `SearchService` and calls its actual `fanout_shards` selector. It checks 16 before and after installing empty settings, a dynamic value of 8, an explicit 16, and fallback to 16 after withdrawing the override. It asserts zero store calls. `coordinate` uses this selector directly as `shards.min(self.fanout_shards())`; unset and explicit 16 become the same numeric input before fanout dispatch. This tests the selection, rather than only the declared setting constant.

The integration test still executes cold searches over all 128 real fixture shards with widths 16 and 8. It retains the lower-depth assertion, zero failed shards, the same 20 ms delay, buffer pool and hard deadlines. It additionally compares exact request counts and hit totals. The existing real width-1/8/64 test is unchanged. One redundant wide search used solely to infer the default is replaced by the exact selector test; no distributed failure, persistence, cold-read or request-budget case is removed.

Production defaults, the selector and dispatcher implementations, budgets, runner capabilities, test selection and required qualification remain unchanged. The unit code is under `cfg(test)`. No round-depth tolerance or longer sleep is introduced.

## Measurements and regression probes

Same four-CPU Linux host and instrumented profile as the failed attempt: Rust 1.97.1, nextest 0.9.152, cargo-llvm-cov 0.9.3, all features, x86-64-v3, debug info disabled, symbols stripped and incremental compilation off. Compilation was warmed before timed runs. The control includes the new exact selector test on both sides and changes only the old versus revised integration fixture. Times below are diagnostic, not gate verdicts; CPU sums user/system process-tree time.

| Sample | Old three-test span | Revised span | Old command wall / CPU | Revised command wall / CPU |
|---|---:|---:|---:|---:|
| 1 | 1.671 s | 1.206 s | 2.446 / 1.833 s | 2.382 / 2.071 s |
| 2 | 1.615 s | 1.312 s | 2.334 / 1.629 s | 1.985 / 1.415 s |
| 3 | 1.651 s | 1.146 s | 2.441 / 1.814 s | 1.844 / 1.196 s |

All six controlled runs passed. The old fixture's occasional failures remain recorded above; a passing control does not establish reliability. Ten additional revised instrumented repetitions passed all three tests without retries (spans 1.079–1.291 s). The exact unit case was about 0.010 s; the retained wide integration was about 1.1 s. Shared-host variation and tool startup are visible, so no full-suite speedup or universal flake-rate estimate is claimed. The material correctness gain is removing the false equality while retaining an exact default oracle.

Run the checks through the normal commands; the instrumentation diagnostics used `cargo llvm-cov nextest --no-report` with the same target selection:

```bash
cargo nextest run --profile ci --locked --all-features -p oss-node --lib --test it \
  -E 'test(fanout_cap::tests::the_default_width) or test(fanout_setting)'
```

Planted regressions were restored before qualification. Changing the production default from 16 to 8 failed the original integration test and the new exact selector test, both exit 100. Ignoring dynamic settings by returning 16 unconditionally failed the new unit test at the value-8 assertion. Hardwiring dispatch to one shard at a time failed the unchanged real width test (`one shard at a time is deeper: 7 against 7`), exit 100. Restored code passed all three checks. No production mutation is retained.

The completed full gate and hosted checks are recorded on the final PR revision. The earlier partial/failed gate, diagnostic profile data and focused green runs do not qualify the branch.
