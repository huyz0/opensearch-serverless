# Test feedback measurements

Measured 2026-12-05, starting at `39086648e95dd8446b0b5ed67c4aed49577fec66`. This is a bounded sweep, not a complete test-value audit. The first change supports focused feedback and records gate timings. The later checkpoint experiment below reduces repeated input construction in an existing required test. Neither selects less qualification. Commands and evidence requirements live in [the local edit loop](ci.md#local-edit-loop).

## Hosted observations

Read the Actions run/job APIs and decoded job logs. All four full `main` samples below restored an exact Rust cache hit and the pinned data cache. They are warm dependencies with workspace compilation/linking, not cold builds. `Finished test profile` separates compilation/linking from nextest's `Summary` execution time. Tests run concurrently; summed test durations are not CPU.

| Run | Revision | Result | Job wall | Test compile/link | nextest execution | Tests passed / skipped |
|---|---|---|---:|---:|---:|---:|
| [47450736923](https://github.com/huyz0/opensearch-serverless/actions/runs/47450736923) | `73c33372` | success | 736 s | 228 s | 305.703 s | 9730 / 96 |
| [47453569387](https://github.com/huyz0/opensearch-serverless/actions/runs/47453569387) | `bc5d4c5d` | success | 698 s | 227 s | 302.152 s | 9730 / 96 |
| [47455085187](https://github.com/huyz0/opensearch-serverless/actions/runs/47455085187) | `ab94e074` | success | 721 s | 225 s | 314.093 s | 9752 / 96 |
| [47457724986](https://github.com/huyz0/opensearch-serverless/actions/runs/47457724986) | `39086648` | success | 697 s | 223 s | 309.477 s | 9754 / 96 |

These jobs spent 31–33 s checking roles separately, 73–76 s in combined fmt/clippy/docs, 11–12 s in tree checks and 18–24 s restoring Rust cache. Builds remain a substantial warm cost. None of these samples establishes the gain from changing incremental compilation or cache keys. No cache change is shipped.

Two successful PR runs, [47452761628](https://github.com/huyz0/opensearch-serverless/actions/runs/47452761628) and [47455458219](https://github.com/huyz0/opensearch-serverless/actions/runs/47455458219), took 1083/1059 s. They compiled tests in 206/200 s, executed 7027/6703 tests in 271.716/257.862 s, then each spent 424 s in the existing changed-lines mutation step. That repeat qualification is required work, not a measured redundant gate.

Failed attempts tell a different story. [47454921937](https://github.com/huyz0/opensearch-serverless/actions/runs/47454921937) spent 172 s compiling and 240.616 s executing 3575 tests (3573 passed, 2 failed, 71 skipped). Both failures took about 0.19 s; the suite's remaining execution, rather than the failing assertion, dominates failure feedback. Their cold-byte mismatch is owned by the active freshness/k-NN work and is deliberately outside this change. The related [text-only run 47455323299](https://github.com/huyz0/opensearch-serverless/actions/runs/47455323299) spent 367 s waiting for exact-commit code evidence and failed closed. [47453534588](https://github.com/huyz0/opensearch-serverless/actions/runs/47453534588) failed PR metadata in a 29 s job without building. These are not equivalent failure costs, and none justifies weakening an assertion or reusing stale evidence.

Job-created-to-started was 3–4 s in these nine samples. Run `47450736923` had a further 489 s between workflow creation and job creation; the API timestamps do not prove whether that was runner queue, concurrency admission or another scheduling delay. Its workflow `run_started_at` equals workflow creation and would hide the delay. The other eight workflow-created-to-job-started intervals were 3–5 s. Do not infer a repository-wide queue bottleneck from this small sample. PR #1672 was open 19 min 2 s and #1674 34 min 50 s; those intervals overlap CI and author activity and cannot be labeled independent-review service time.

## Suite sweep and ranked candidates

Durations below are observed per-test process wall ranges across the four full runs, not projected savings or CPU profiles. Source inspection identifies work/waits; a causal CPU split needs isolated `time` samples. No test is declared low-value solely because it is slow or overlaps another test's path.

The latest full run's 9754 result rows have median 0.034 s and 90th percentile 0.200 s; 9260 tests are under 1 s, and 62 are at least 10 s. The slowest 100 account for 44.6% of the 3164.250 s summed process wall durations (which overlap). The `oss-node::server` binary alone contributes 1356.030 s across 1073 tests. These totals guide the sweep; they are neither CPU measurements nor predicted critical-path savings. Removing many cheap cases without auditing their distinct boundary assertions is a poor first trade.

| Priority | Candidate and observed wall time | What can change safely; what must remain |
|---|---|---|
| First slice | Focused edit feedback; full warm hosted execution is 302–314 s plus compilation | Use existing affected-crate classification and an explicit package/target for repeated edits. Keep full local qualification, mutation scope, hosted capabilities and reviews. Record timings so the next optimization has a baseline. Implemented. |
| Measured follow-up | `knn_models_train::a_blob_over_a_mebibyte_is_its_own_object_and_a_delete_removes_it`, 38.338–46.114 s in the initial hosted samples | [The storage experiment](test-model-storage-measurements.md) retains real training and the exact 1 MiB + 28-byte blob with fewer centroids at a larger dimension. A cheap small-dimension case preserves 64-centroid coverage; real consumer, CRC and cost assertions are strengthened. Paired isolated samples save about 10% wall and 24–28% CPU for this case; full-suite gains remain unverified. A serialized replacement and compiler-profile change were rejected. Extracted independently of #1701’s fanout correction. |
| Next experiment | `oss-anomaly` checkpoint corruption, 34.280–35.461 s; reservation grid, 32.831–33.613 s | Already isolated pure unit tests, so mocking integration cannot help. The corruption test retrains one seeded model, then clones, rechecksums and restores many damaged blobs; valid-checksum structural mutations must remain. Profile byte-copy/checksum/restore costs before considering an immutable trained fixture. The grid covers different sizes and allocation bounds; combining with the corruption case would lose isolation and useful diagnostics. No sampling reduction or smaller boundary grid is justified yet. |
| Preserve measurement | `commit_cost` 40.288–40.382 s; `bucket_cost` 39.281–39.539 s | Cost assertions depend on continuous writes, idle/checkpoint windows and real takeover; one test already compares three modes concurrently. Keep request/byte budgets and the exclusive scheduling used for latency comparisons. Sharing a booted cluster would contaminate cold and cost baselines. |
| Preserve failure integration | split mover before/after switch, about 33.5–34.2 s each; graceful leave, 32.248–32.420 s | Distinct persistence/fencing failure points with every acknowledged document checked. The before/after cases share a rig, not equivalent oracles. Keep real nodes and frozen/killed owners. Readiness waits are candidates only where the required event is observable with a bounded hard deadline; replacing a lease/window observation by an early success is invalid. |
| Needs an observation hook | `plugins_off_memory`, 31.731–32.444 s | Four 7 s settles plus allocator quiescence check plugin loops and live-switch memory. A tick/config-applied acknowledgment could replace readiness sleeps, but mere HTTP readiness or a steady heap does not prove every loop ran. Preserve process-global allocator isolation and cold/on/off measurements. |
| Needs an observation hook | ISM count transitions, about 21–31 s | Three real nodes, a startup lease wait, an 8 s negative observation and real owner/writer failures. Injected time or an acknowledged evaluation could accelerate the negative window; polling only until `small` is seen cannot show it stayed there. Keep all failure variants and the production deadlines. |
| Lower return | merge additional test binaries, share global rigs, blanket mocks, remove cheap cases | Many pure behavior cases are already table-driven; most integration cases use emulator/fs stores, not external services. More merging can reduce linking but can break allocator/process-state isolation and worsen focused rebuilds. Audit assertions and setup separately before combining. Cheap distinct boundary/error cases are poor deletion targets. |

An outlier PR test, `security_authz::every_registered_route_has_an_action_row`, took 62.335 s in one sample. It checks the real assembled router's registered routes against the action table, including prefix routes. A mock list would make this a test of the list and could miss an unguarded newly registered route. Measure repeat assembly/drop costs before changing it; the one outlier is not a stable bottleneck.

The highest-cost tests reviewed have distinct oracles. No uniquely covered integration case was removed, no test was combined merely because it shares setup, and no fixed negative-observation window was shortened. The next fixture substitution needs before/after repetitions and the same planted regression caught through the original and replacement entry points. Lower required coverage, narrower final selection, changed mutation limits and budget tolerances are separate policy proposals, not performance fixes.

## Reproduced metadata assertion failure

[The segment-count investigation](test-metadata-count-measurements.md) found a valid CRC footer that fools the nested-index helper's byte-pattern search into returning zero documents. Native metadata parsing and a deterministic serializer fixture remove that counterexample while preserving the original count, field and term assertions. Both old and new helpers still catch missing nested children through the existing caller. This is a reliability fix; no faster successful-suite execution or failure frequency is inferred from the probes.

## Local reproduction and limits

Use the same pinned toolchain, profile, flags, features, target directory and data cache for warm comparisons. Keep logs of failed samples as well as successful ones. The edit helper's banner distinguishes its smaller scope from sign-off. Gate phase reporting is diagnostic only and preserves the first failing command's status. `dev-feedback-test.py`, run by `selftest-checks.py`, plants missing/unknown inputs, a failing command and duplicate failure output; it proves fallback, failure propagation and timing parsing without recursively running qualification.

Local host: Linux x86-64, 4 CPU quota, 16 GiB memory limit, 32 GiB writable filesystem; Rust 1.97.1, nextest 0.9.152, cargo-llvm-cov 0.9.3. Normal build/edit samples used `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`, the default `target/`, all features and the configured x86-64-v3 target flags. Registries, pinned engine data and the toolchain were preinstalled. There were preexisting build artifacts; this is not a from-empty network/setup benchmark.

| Local command/scope | Observed elapsed | Build / execution | Evidence and limits |
|---|---:|---|---|
| `cargo test --locked --workspace --all-features --no-run --timings` | 590.761 s | compile/link only | Initial current-revision/profile build; overlapped one-time nextest installation (310 s) and later artifact-space work. Provisional, not an uncontended cold baseline. |
| `cargo nextest run --no-run --locked --all-features --workspace --timings` | 5.466 / 4.010 / 7.143 s | Cargo 0.70 / 0.46 / 0.86 s; nextest also enumerates binaries | Identical normal inputs; workspace reused rather than rebuilt. First two samples overlap artifact-space work. No cache setting was changed to obtain this reuse. |
| `python3 scripts/dev-check.py -p oss-doc` | initial 234.123 s; warm 32.343 / 31.411 s | initial lint 45.34 s and test compile 164 s; warm compile under 0.6 s, execution 2.0–2.6 s | 290 passed / 3 existing skips each time, plus selected lint and doctests. Selecting a package changed feature unification and required a first build. |
| `python3 scripts/dev-check.py -p oss-doc --quick` | 4.118 / 3.068 / 3.478 s | execution 2.041 / 1.739 / 1.798 s | Same 290 passed / 3 skips and selected lint/doctest commands; explicitly omits the roughly 25 s of tree checks/workspace formatting measured in the warm rows above. This is narrower edit feedback, not faster qualification. |

The initial Cargo timing graph contains 509 compiled test targets, 189 for `oss-node`. Their compiler-process durations overlap and do not isolate linking. The node test targets sum to 637.73 process-wall seconds. The longest compiler units were `lucene-search` 296.07 s, `lucene-index` 185.69 s and `lucene-codecs` 135.60 s; Cargo identifies substantial code generation within these units. This supports preserving warm dependency builds before pursuing speculative cache changes or blaming one source file. It does not establish a benefit from merging any particular binaries.

Three isolated, single-test-thread runs of the anomaly corruption/reservation pair took 41.705 / 42.187 / 40.833 s including runner startup, with 41.720 / 42.226 / 40.819 s combined user/system CPU. Checkpoint corruption itself took 20.061–20.527 s and reservation-grid coverage 19.040–19.824 s. These are compute costs. In contrast, an isolated plugin-memory test took 31.481 s (33.251 s including runner startup) and 2.797 s combined user/system CPU: its observation/settle windows dominate. All assertions passed without retries. Reproduce with the same normal build inputs:

```bash
time cargo nextest run --profile ci --locked --all-features --workspace --test-threads 1 -E 'package(oss-anomaly) and (test(a_checkpoint_that_is_wrong_in_any_way) or test(what_a_model_reserves_covers))'
time cargo nextest run --profile ci --locked --all-features --workspace --test-threads 1 -E 'binary(plugins_off_memory)'
```

A clean detached checkout of `16b1779d93c7e106522e268f1261a149fe5d89b8`, with an empty target but preinstalled tools/registries, ran `scripts/bootstrap.sh --no-gate`, the plan command, tree checks and `python3 scripts/gen-docs-site.py --check` successfully. `python3 scripts/dev-check.py -p oss-types --quick` took 2.508 s initially and 1.790 s warm; both ran 16 tests successfully, with no skips. This proves the documented entry point from a fresh checkout, not installation from an empty machine. A real empty-name selection returned nextest exit 4. A planted missing-index-input regression failed the cancellation fixture; restored code passed. Independent reviews found no remaining issues after that fix and the retry-accounting correction.

The normal all-feature test binaries approached this filesystem's capacity. Debug symbols were stripped only from completed disposable local artifacts after compilation to recover space; this is an environment workaround, not a shipped cache/profile change or a claimed benchmark gain. A separate small instrumented probe confirmed that `CARGO_PROFILE_TEST_STRIP=symbols` retains usable line-coverage maps (16 tests, 96.98% lines for `oss-types`); it does not qualify the workspace. The final full-gate invocation and its exact environment/result belong in PR evidence.

The next attempt on `3396853e` passed all pre-coverage steps, compiled instrumented tests in 465 s, then stopped after 456.344 s of execution: 6312 passed, one snapshot-search test could not create its temporary directory (`StorageFull`), 3441 were not run, and the existing 96 skips remained. This was a resource failure, not qualification. The timed gate retained exit 100 and total 967 s. Raw coverage alone produced 7413 files / 7,333,778,928 bytes (6.83 GiB). The failed log and profile hashes/sizes were retained before removing that regenerable raw data and some static build archives to recover the workspace.

A controlled fresh-profile `oss-types` probe compared the default PID layout against `LLVM_PROFILE_FILE_NAME='coverage-%b-%4m.profraw'`, with 16 concurrent test cases and the same toolchain/profile. Default: 20 raw files / 260,784 bytes. Build-ID merge pool: 6 files / 59,744 bytes. Complete per-file coverage JSON, including line/region counters, was equal. All 568 checked ELF build artifacts had build IDs. LLVM's [documented pooling](https://clang.llvm.org/docs/SourceBasedCodeCoverage.html#running-the-instrumented-program) locks and updates a bounded set of files per instrumented binary; `%b` adds its build identity. The final constrained-Linux attempt uses this supported opt-in instead of changing any gate, test, exclusion or floor. This does not establish compatibility on other platforms, and it is never permission to merge stale profiles or use `--no-clean` for sign-off.

A qualification attempt on `dcaed5c2` was deliberately stopped after the pre-coverage steps to fix another selection fixture: Git's rename detection omitted the source of committed/staged moves. The new fixture failed first, then passed with rename detection disabled for path collection. The cancellation also exposed that an EXIT-only timing trap could print the last command's zero status on SIGTERM even though Git rejected the push; explicit HUP/INT/TERM exits now retain 129/130/143 in the timing summary, and a planted signal fixture verifies it. That canceled attempt was not a passing gate and published no branch. Failed/canceled logs are retained alongside the successful edit samples.

No product test was replaced in this slice. A fresh dependency/toolchain download, hosted cold-cache build, execution on Windows/macOS, CPU attribution inside individual Rust functions, a repeat incremental source-edit comparison and independent-review service time remain unverified. A fixture replacement or incremental/cache change needs its own before/after evidence and preserved regression oracle.

## Checkpoint corruption input reuse

The second experiment starts from `c4441a81c0fc3438977b84976235e86623d9e6fb` on an independent branch. It changes only the anomaly checkpoint test's input construction and adds a small byte-equivalence test. Production model training, restore, checksum validation and feeding are unchanged. The k-NN fixture candidate remains outside this branch to avoid overlap with active work.

Temporary phase instrumentation ruled out a trained-model fixture: setup took 0.224/0.258 s, while the structural corruption cases took 19.974/20.239/20.000 s. The two detailed phase runs spent 2.893/2.893 s constructing checksums, 6.278/6.259 s restoring models, and 10.927/10.700 s feeding surviving models. A prebuilt checkpoint would save little and add a format-dependent artifact. The distinct restore and feed work remains required.

Instead, the test reuses one mutation buffer, resets its changed byte after each case, and resumes FNV-1a from the unchanged prefix as mutation offsets advance. Every offset, flip, checksum, restore and twenty-point survival probe remains. On the measured 502,428-byte checkpoint, the test helper hashes 1,234,410,686 bytes instead of 2,467,384,620; production restore still checks the full body for every input. These byte counts describe test-input construction, not S3 traffic or predicted elapsed savings.

The same Linux host, Rust 1.97.1, nextest 0.9.152, x86-64-v3 flags and normal test profile were used before and after. `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`, and one separate warm `CARGO_TARGET_DIR` were identical. The crate has no production dependencies; Cargo's existing profile settings were unchanged. Compilation was completed before timing. Runs were sequential, with no concurrent local build or test workload. Shared-host variability remains.

| Sample | Before test wall | After test wall | Before command wall / CPU | After command wall / CPU |
|---|---:|---:|---:|---:|
| 1 | 19.967 s | 19.786 s | 20.580 / 20.604 s | 20.255 / 20.315 s |
| 2 | 20.240 s | 18.492 s | 20.829 / 20.843 s | 19.089 / 19.087 s |
| 3 | 20.644 s | 18.575 s | 21.292 / 21.300 s | 19.189 / 19.198 s |

Test wall is nextest's observed case duration. Command wall and combined user/system CPU are Bash `time` around the actual nextest command, including runner startup and warm Cargo checks. Median test wall fell 1.665 s (8.2%); median command CPU fell 1.645 s (7.9%). This is a per-test result. It does not establish a full-suite critical-path gain, cold-build improvement, or effect on other platforms or instrumented coverage runs.

Reproduce in separate before/after checkouts with the same target/profile inputs, completing the build before the three timed runs:

```bash
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
export CARGO_TARGET_DIR=/tmp/anomaly-timing-target
cargo nextest run --profile ci --locked --all-features -p oss-anomaly --lib \
  -E 'test(a_checkpoint_that_is_wrong_in_any_way)' --no-run
for sample in 1 2 3; do
  time cargo nextest run --profile ci --locked --all-features -p oss-anomaly --lib \
    -E 'test(a_checkpoint_that_is_wrong_in_any_way)'
done
```

The permanent equivalence test compares complete generated bytes against an independent full-body checksum and fresh-buffer reference, including a separate literal offset basis. Lengths straddle the first mutation and subsequent stride boundaries, including empty ranges. Resetting the resumed hash to the initial offset basis was planted as a regression: this test failed at length 356, offset 347, flip 255, exit 100. A wrong generator basis also failed at length 49, offset 40, flip 255, exit 100; restored code passed in 0.005 s.

A temporary diagnostic on the real trained checkpoint also compared every complete generated blob to the original full-hash algorithm: all 4,911 cases matched byte for byte. The real caller rejected 3,503, restored 1,408, and executed all 28,160 follow-up feeds. This diagnostic's extra reference hashing is excluded from the timing samples. No prefix cache or model state crosses tests or runs.

Production regressions were planted and restored separately on the original and changed test implementations, through `cargo nextest run --profile ci --locked --all-features -p oss-anomaly --lib -E ...`. Disabling checkpoint checksum validation failed the original corruption test and the changed corruption test at the same `bit flip at 997` assertion, both exit 100. Disabling leaf-mass validation failed the retained `a_leaf_whose_mass_disagrees_with_the_points_held_under_it_is_refused` assertion on both implementations, both exit 100. With both guards restored, all seven checkpoint-related tests passed (including the new equivalence test). No planted product change or phase instrumentation remains.

Required full qualification and independent review are recorded on the final PR revision. No test, corruption stride, survival window, budget, coverage floor, timeout, runner capability or mutation scope is reduced by this experiment. Further work should measure the remaining restore/feed cost before replacing any of its oracles; the anomaly allocation grid and distributed/cost cases remain unchanged.
