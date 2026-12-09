# IVF spill (SOAR) as a measured per-field parameter

## Serves

[ivf-quantizer](../ivf-quantizer/SPEC.md), ADR 0135 (explicit native ANN formats) and ADR 0196 (build nothing until a measured need). Evidence prompting this: arXiv 2511.14748 (cloud-native vector search) measured, for a SPANN-style cluster index behind a 4 GB cache, that lowering vector replication from 8 to 2 read 3.09x less data per query and gave 2.03x QPS, while with 1 GB or 8 GB caches replication 8 won again. Our position differs from that paper's: `lucene-ivf` spills each vector into **one** extra cluster with SOAR (`IvfParams::spill: Option<f32>`, `kmeans::soar_assign`), the default is **no spill** (`IvfParams::default`), and `KnnVectorsFormat::Ivf` carries only cluster size, rerank encoding and quantizer, so the node cannot turn spill on today. The paper's range (8 to 2) is not ours (1 to 2). This spec is therefore a **measurement first**, and the knob only if the measurement wins.

## Change

0. **Cheap first step.** Run `ivf_bench --spill` (off, and lambda 0.5/1.0/2.0, fixed now) at the node's cluster size 128 and f32 rerank, on clustered and low-rank synthetic sets at 32, 128 and 768 dimensions plus one real embedding set (word2vec via `benchmarks/ivf/prepare.py`; if not feasible the gap is stated), 3 seeds, 100K vectors at all dimensions and 1M at 128. Report nprobe at equal recall@10 (interpolated at 0.90 and 0.95), recall@100, latency, entries and segment bytes: all cache-independent. Spill can only help if nprobe at equal recall drops by clearly more than segment bytes grow. If not, record and stop.
1. **Measure the cache effect (only if step 0 shows a win; this is a harness build, not an `ivf_bench` flag).** Extend lucene-rust's `ivf_bench` (it already takes `--spill`) or a node-side ignored test to compare spill off and on (lambda 1.0, plus one or two values) over: the cluster-size and quantizer defaults; vector sets of 100K and 1M at 128 and 768 dimensions, one clustered and one low-rank (the ADR 0135 sets); page-cache sizes of 25%, 100% and 400% of the posting bytes; reporting recall@10 and @100 at equal calibrated depth, `nprobe` needed, bytes read per query, ranged GETs per query, cache hit rate, segment bytes, write CPU and merge CPU, on the emulator with latency and on RustFS (provisional, per "Emulator numbers are provisional").
2. **Only if** spill shows a win in most cells (fewer bytes read per query at equal recall, with segment growth bounded), build it: a new `KnnVectorsFormat` variant or parameter carrying spill (a format-attribute change that must stay readable by existing segments and by the Java shell reading `ivf` is not required: `ivf` is Rust-only), exposed as `parameters.soar_lambda` (`false` default until the numbers say otherwise, a number for lambda) in the mapping and as a per-index setting default; ADR 0135 gets an amendment. The Java shell needs no change to read `ivf` because `ivf` is a Rust-only format (ADR 0135).
3. If the measurement loses or is mixed, record it in `docs/knn-measurements.md` and an ADR 0135 amendment and change nothing. This builds nothing until a measured need, in line with ADR 0196.

## Acceptance criteria

- AC-1: the step-0 table (and the step-1 table if run) is in `docs/knn-measurements.md` with the commit, hardware and "provisional" mark; VERIFIED names the exact `cargo run --release -p lucene-ivf --example ivf_bench ...` commands.
- AC-2: the rule is committed before the run and VERIFIED cites that commit. A cell is dataset x dimension x size x cache x quantizer, with the best of the fixed lambdas. Spill is built only if, at equal recall@10 (interpolated), it lowers bytes read per query in at least two thirds of the cells with 25% and 100% caches, total segment bytes grow at most 40% (rerank vectors are stored once), write and merge CPU grow at most 50%, recall@100 and p99 latency do not regress beyond 5%, and the 400% cells show no regression beyond 5% (a full cache cannot save bytes, so they are a guard, not a vote). Results use 3 seeds and a stated tolerance.
- AC-3 (only if built; the change is in lucene-rust, with a rev bump here): the spill parameter is threaded through the format variant, the `IvfGroupWriter` params and the merge path, and a merge test asserts a merged segment keeps its spill; existing indexes and segments read unchanged; a mapping without the parameter writes what it writes today byte for byte; new tests cover write, merge (clusters rebalanced with spilled entries), search with a filter, and exact `rescore`; the request-budget rows for ivf cold search are unchanged or lower.
- AC-4 (only if built): the parameter and any default setting are persisted settings, not env, with both modes covered by tests in CI (`docs/principles.md#switches-and-defaults`).

## Test plan

AC-1 is a recorded run, not a unit test; its numbers are checked by `check-verified`'s evidence line. AC-3 tests, if built, are written first and seen red.

## S3 request budget

None for the measurement. If built: writes unchanged (the codes live in the same segment blob, up to double for the spilled entries); reads per query are the measured figure of AC-1.

## Switch

Off (no spill) until AC-2 is met; then default decided by the same measurement, overridable per field.

## Risks

Spill doubles code bytes and can lose to no-spill when the cache is large (the paper's own 8 GB case); calibration (`calibrate.rs`) may already capture most of the gain; the paper ran on another store and index family, so its figures are a hypothesis only.
