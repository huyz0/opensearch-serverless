# Search segment slices: a long search uses idle cores

> Superseded 2026-12-30 for searches for hits ([ADR 0173](../../adr/0173-a-long-search-hands-its-segments-to-idle-cores-behind-a-setting.md)): they run as one collector whatever `serverless.search.segment_slices` says. The setting now splits aggregation passes only ([ADR 0174](../../adr/0174-metric-and-histogram-aggregations-split-across-idle-cores-behind-a-setting.md)).

## Serves

A search over a shard with many segments searches them one after another on its own thread. A query that scans millions of documents (a count of every match, a disjunction nothing prunes) then takes the sum of its segments while the node's other cores sit idle. A search that turns out to be long can hand the segments it has not reached to the idle cores and take the longest slice's time instead.

## Decision

- `serverless.search.segment_slices`: node scope, dynamic, default 1 (never splits), 1 to 32, resolved cluster register first as the other node settings are (`crates/node/src/search_fanout.rs`). Pushed to the reader before each shard search.
- A search that is allowed slices keeps its thread for the first 0.5 ms, looking at the clock every four segments. It splits only when, going by the share of documents covered in that time, it still has 1.5 ms to go (`oss_reader::search_slices`). A query that finishes first wakes no pool thread and sees one collector, as before.
- How many collectors the rest may go to is asked at the moment of the hand-off, not when the search starts: at most `min(setting, idle cores + 1, a hit's reserved bytes / a score doc)`, where idle cores are the cores less the shard searches in flight. A loaded node searches as it always did. If the answer is 1 the search stays on its thread and asks again four segments on.
- The rest is not split in advance: each collector claims the next unsearched segment in document order until none is left, and the search's own thread is one of them, so a busy pool that starts a slice late costs nothing.
- Each slice keeps its own top window; the reduce sums the counts (a lower bound when any slice stopped counting), keeps the best `window` hits, the lower document first among equal scores. The totals reported are clamped to `track_total_hits` as before.
- Only the default score-sorted top-hits path (`collect_top`, no `min_score`, no `terminate_after`, no field sort) is sliced. Field sorts (see AC-7), `min_score`, `terminate_after` and counts still search sequentially; aggregations are split by AC-8: their order of floating-point sums and early stops is part of their answers.
- No request, format or memory-reservation change: the same segments are read; each extra slice holds one more top window of at most `window` hits.
- The search is `lucene_search::IndexSearcher::search_manager_escalating` (lucene-rust).

## Acceptance criteria

- AC-1: with the setting unset (1), nothing changes: every existing search test passes unchanged and no slice is made.
- AC-2: a search cut into 2, 3, 8 or 64 slices returns the hits, total, exactness and max score of one collector, across queries that count everything, stop counting at a limit, score a bool, and match nothing (`slices_return_the_hits_and_totals_of_one_collector`), and the reduce keeps the best window and a lower-bound relation (`reduce_*` unit tests).
- AC-3: the setting is a persisted cluster setting: the cluster register's value is what the reader is handed at the next search, and clearing it puts it back to 1.
- AC-4: a search takes no more slices than the setting, the cores left idle by the searches in flight, and the memory cap; none when every core is taken.
- AC-6: a search that is not long keeps its thread whatever the setting, and the equivalence test splits at least one search (so it cannot pass by never splitting).
- AC-5: no query under about 1.5 ms is slower beyond noise with the setting on, idle; and with the setting on a query of several milliseconds is faster idle and no slower at as many clients as cores. Measured, provisional (below).

## Measurement

See VERIFIED.md. Provisional: in-process emulator, 4 cores, release build.
- AC-7: a field-sorted search (no `track_scores`) is cut the same way: it starts on its thread and hands its remaining segments on once long, and returns the hits, total and exactness of one collector (`slices_return_the_hits_and_totals_of_one_collector`, its sorted bodies; lucene-rust's `sorted_search_fixtures` against Lucene). A sort that is short, or has `track_scores`, is one collector.

## Aggregations ([ADR 0174](../../adr/0174-metric-and-histogram-aggregations-split-across-idle-cores-behind-a-setting.md))

- A pass of the aggregation engine (`Run::engine`) over a tree made only of numeric metrics, `histogram`, `date_histogram`, `range` and `filters` (`lucene_aggs::agg_reduce::is_reducible`) is split into contiguous runs of segments with about equal documents, at most `slices_now()` of them and one per two segments, only when the query is estimated to match at least 65,536 documents and the tree is not a childless `date_histogram`/`range` (answered from the points). Slices run concurrently; `agg_reduce::reduce` merges them (buckets by key, owners remapped, merged bucket count held to the bucket limit). Any other tree, and the setting at 1, run one slice as before. The split is decided before the pass, not by time.
- AC-8: a split pass returns the aggregations of an unsplit one for metrics, a histogram with metrics under it, `range` and `filters`, and a `terms` tree is untouched (`split_aggregations_equal_unsplit_ones`, which asserts some pass split and that setting 1 splits none; lucene-rust `tests/agg_reduce.rs` for every slicing, the bucket limit and the refusal of `terms`).
- AC-9: no aggregation under the threshold is slower beyond noise with the setting on; one over it is faster idle. Measured, provisional (VERIFIED.md). Sums merge compensated in slice order: they may differ from the unsplit sum in the last bit, and the same slices give the same bits.
