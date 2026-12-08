# IVF spill (SOAR) as a measured per-field parameter

## Serves

[ivf-quantizer](../ivf-quantizer/SPEC.md), ADR 0135 (explicit native ANN formats) and ADR 0196 (build nothing until a measured need). Evidence prompting this: arXiv 2511.14748 (cloud-native vector search) measured, for a SPANN-style cluster index behind a 4 GB cache, that lowering vector replication from 8 to 2 read 3.09x less data per query and gave 2.03x QPS, while with 1 GB or 8 GB caches replication 8 won again. Our position differs from that paper's: `lucene-ivf` spills each vector into **one** extra cluster with SOAR (`IvfParams::spill: Option<f32>`, `kmeans::soar_assign`), the default is **no spill** (`IvfParams::default`), and `KnnVectorsFormat::Ivf` carries only cluster size, rerank encoding and quantizer, so the node cannot turn spill on today. The paper's range (8 to 2) is not ours (1 to 2). This spec is therefore a **measurement first**, and the knob only if the measurement wins.

## Change

1. **Measure (no product code).** Extend lucene-rust's `ivf_bench` (it already takes `--spill`) or a node-side ignored test to compare spill off and on (lambda 1.0, plus one or two values) over: the cluster-size and quantizer defaults; vector sets of 100K and 1M at 128 and 768 dimensions, one clustered and one low-rank (the ADR 0135 sets); page-cache sizes of 25%, 100% and 400% of the posting bytes; reporting recall@10 and @100 at equal calibrated depth, `nprobe` needed, bytes read per query, ranged GETs per query, cache hit rate, segment bytes, write CPU and merge CPU, on the emulator with latency and on RustFS (provisional, as the repo's rule 7).
2. **Only if** spill shows a win in most cells (fewer bytes read per query at equal recall, with segment growth bounded), build it: a new `KnnVectorsFormat` variant or parameter carrying spill (a format-attribute change that must stay readable by existing segments and by the Java shell reading `ivf` is not required: `ivf` is Rust-only), exposed as `parameters.spill` (`false` default until the numbers say otherwise, a number for lambda) in the mapping and as a per-index setting default; `ADR 0135` gets an amendment.
3. If the measurement loses or is mixed, record it in ADR 0196's measurement list and change nothing.

## Acceptance criteria

- AC-1: the measurement matrix of item 1 is run and its table is in `docs/knn-measurements.md` with the commit, hardware, and the "provisional" mark; each cell has all of the listed columns.
- AC-2: the decision is stated from the table by a rule written before the run: spill is built only if it lowers bytes read per query at equal recall@10 in at least two thirds of the cells with the 100% and 25% cache sizes, and segment bytes grow no more than the codes' doubling.
- AC-3 (only if built): existing indexes and segments read unchanged; a mapping without the parameter writes what it writes today byte for byte; new tests cover write, merge (clusters rebalanced with spilled entries), search with a filter, and exact `rescore`; the request-budget rows for ivf cold search are unchanged or lower.
- AC-4 (only if built): the parameter and any default setting are persisted settings, not env, with both modes covered by tests in CI (rule 8 of AGENTS.md of the repo and `docs/principles.md#switches-and-defaults`).

## Test plan

AC-1 is a recorded run, not a unit test; its numbers are checked by `check-verified`'s evidence line. AC-3 tests, if built, are written first and seen red.

## S3 request budget

None for the measurement. If built: writes unchanged (the codes live in the same segment blob, up to double for the spilled entries); reads per query are the measured figure of AC-1.

## Switch

Off (no spill) until AC-2 is met; then default decided by the same measurement, overridable per field.

## Risks

Spill doubles code bytes and can lose to no-spill when the cache is large (the paper's own 8 GB case); calibration (`calibrate.rs`) may already capture most of the gain; the paper ran on another store and index family, so its figures are a hypothesis only.
