# Janitor shutdown wait measurements

Measured from main `36841f6c45463d1c5f6d2c9de4318e11d3c15d48` on 2026-12-05, independently of open PRs #1683 and #1686. No active product branch overlapped the janitor timer at the start of this experiment.

## Candidate selection

The anomaly allocation grid remained compute-bound in three isolated original runs: case wall 20.218/19.943/19.565 s, command wall 20.655/20.448/20.108 s and command CPU 20.675/20.435/20.112 s. All passed. Temporary diagnostic timers, removed afterward, split the same inputs into construction and real feeds. The two expensive rows were 30 trees, 256 samples, 60 shingle steps and five features (7.199–7.898 s feeding), and 100 trees, 2048 samples, eight steps and one feature (11.681–12.145 s feeding). Combined setup stayed below 45 ms in each of three diagnostics. No sleep or retry was involved.

The grid executes 4036 real feeds, including 1485 scores in the largest-sample row. Those feeds exercise tree growth and replacement under different allocation bounds. A prebuilt trained model would omit the transitions; suppressing scores or shortening the grid would change the exercised `Model::feed` paths. Equivalent regression coverage for that replacement has not been established. Reusing its input vector targets tiny fixture work while model compute dominates. The test and its inputs are retained unchanged. This measurement rejects that fixture substitution; it does not rule out a separately measured production algorithm optimization.

In contrast, hosted CI [47487564821](https://github.com/huyz0/opensearch-serverless/actions/runs/47487564821/job/145572627825) reported `notifications_notifier::an_assembled_node_holds_the_sender_and_it_sends_nothing_while_notifications_are_off` at 60.090 s, against 0.023 s in the corresponding local full gate and 0.071 s in an earlier hosted full run. Its body has no sleep. One outlier is not a stable runtime or proof of a cause. Inspection found a plausible shutdown race common to assembled nodes: `JanitorTimer` waited before checking the stop flag.

## Stop-before-wait regression

`Drop` sets the flag under the mutex, notifies the condition variable and joins the worker. If the worker starts afterward, or reaches its next wait after the notification, the old code unconditionally waits out `janitor_every` before noticing the already-set flag. The assembly default is 60 seconds. A condition-variable notification is not stored for a later waiter.

Extract the existing wait into a private helper called directly by the real worker, preserving its behavior before applying the fix. The regression calls that same wait with a stop already sent and the unchanged 60-second interval, and requires it to return within a generous five-second bound. It first failed after 60.01 s with `a stop already sent waited out the janitor interval`, exit 100. The interval bounds the old failure rather than an unbounded hang. The live zero-interval case separately checks that a due tick is still admitted.

The fix checks the stop flag while holding its mutex before entering the wait; the post-wait check remains. The mutex and atomic release-and-wait close the notification race. Live intervals, spurious-wake behavior, sweep configuration, in-flight-pass joining, production deadlines and all request budgets stay the same. The check allocates nothing and performs no store request. It does not change the collector or its durability/pin/grace rules.

## Repeated measurements and retained integration

Four-CPU Linux quota, 16 GiB memory limit, Rust 1.97.1, nextest 0.9.152, all features and x86-64-v3. Comparisons keep the existing test profile, target directory and flags fixed: `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_PROFILE_TEST_STRIP=symbols`, `CARGO_INCREMENTAL=0`. Registries and dependencies were populated. Build first, then run sequentially without another local build/test workload. CPU is combined user/system process-tree time from Bash `time`; nextest spans overlap in full suites and are not CPU.

The original controlled wait fails its five-second return assertion after the full interval; the revised wait passes. Compilation is excluded from these three warm repetitions:

| Sample | Original case wall | Revised case wall | Original command wall / CPU | Revised command wall / CPU |
|---|---:|---:|---:|---:|
| 1 | 60.010 s | 0.006 s | 60.966 / 1.220 s | 0.535 / 0.546 s |
| 2 | 60.026 s | 0.007 s | 60.868 / 1.079 s | 0.513 / 0.525 s |
| 3 | 60.013 s | 0.011 s | 60.930 / 1.162 s | 1.149 / 1.162 s |

This removes an interval of shutdown waiting in the controlled ordering. Runner/startup CPU varies; no compute-speed claim follows. The unmodified real notifier integration was healthy in three local controls, taking 0.020/0.020/0.020 s before and 0.022/0.022/0.022 s after. Command wall/CPU was 0.567/0.579, 0.546/0.563 and 0.533/0.544 s before, versus 0.559/0.577, 0.578/0.595 and 0.553/0.572 s after. Its median is not improved. No stable bottleneck, historical causality, full-suite critical-path saving or outlier frequency is inferred from those samples.

The real janitor live/default-live and dry-run integration cases remain unchanged. Temporarily suppressing `JanitorPass::run` failed `the_janitor_timer_sweeps_the_shards_the_node_holds` through the real `cargo nextest --test server` entry point both before and after the stop fix: `the janitor deleted nothing`, exit 100. No relaxed budget or mock replaces collection.

## Reproduction and limits

Use the same toolchain, Cargo profile, features and target directory, build before timing and retain failed samples:

```bash
cargo nextest run --profile ci --locked --all-features -p oss-node --lib \
  -E 'test(janitor_timer::tests)' --no-run
time cargo nextest run --profile ci --locked --all-features -p oss-node --lib \
  -E 'test(janitor_timer::tests::a_stop_sent_before)'
cargo nextest run --profile ci --locked --all-features -p oss-node --test server \
  -E 'test(notifications_notifier::an_assembled_node) or test(assemble::the_janitor_timer) or test(assemble::a_janitor_set) or test(assemble::a_node_starts_with_its_janitor)'
```

The controlled pre-stopped wait establishes the race, not the cause of a historical outlier or a median/full-suite improvement. Healthy node-assembly cases are expected to remain fast; the removed cost occurs only when shutdown precedes the worker's wait. A fresh toolchain/dependency download and cross-platform execution remain unverified. Full local/hosted qualification and independent review belong to the final relevant revision. No test, coverage floor, mutation scope, timeout, observation window, capability assertion, budget or required gate is removed or relaxed.
