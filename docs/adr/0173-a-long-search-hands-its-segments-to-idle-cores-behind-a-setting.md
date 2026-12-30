# 0173: A long search hands its unsearched segments to idle cores, behind a setting, default off

**Status:** Superseded 2026-12-30: a search for hits is one collector over the segments in order again, as Lucene's `IndexSearcher` without an executor. lucene-rust removed the escalating searches (#1058: no Java counterpart, threads outside any budget), and two independent reviews plus a tie-break chose to drop the feature rather than restore or re-implement it: off by default, gains only provisional (4-core emulator) and mixed under load. Aggregation passes still split ([ADR 0174](0174-metric-and-histogram-aggregations-split-across-idle-cores-behind-a-setting.md)). Accepted after two independent reviews, 2026-12-07 (see Review).

## Context

A search over a shard with many segments runs them one after another. A first slicing design (slices from the start, then slices only for queries with many estimated matches) measured slower or equal: a hand-off to the pool costs more than the 6 to 300 us most searches take, and the match estimate is an upper bound (`match_all` and a range count look large and cost microseconds). See [the spec](../specs/search-segment-slices/SPEC.md).

## Decision

1. `serverless.search.segment_slices` is a dynamic persisted node setting, default 1 (off), 1 to 32.
2. When above 1, a search keeps its thread for 0.5 ms and hands its unsearched segments on only if, by the share of documents covered, it still has 1.5 ms to go; the collectors claim the segments in document order, at most the idle cores' worth (cores less the shard searches in flight, asked at the hand-off) and what a hit's reserved bytes cover. Nothing is estimated up front: the search's own progress is the cost model.
3. Only the default score-sorted top-hits path is sliced. Sorts, `min_score`, `terminate_after`, counts and aggregations stay sequential.
4. The default stays 1 until a measurement on the target hardware (16 vCPU) shows no downside under load; the timings in the spec are 4 cores on the emulator.

## Consequences

Same requests and same answers; a long query on an idle node is about 1.7x faster in the measurements; each split search holds one more top window per slice and uses rayon pool threads. The process-wide slice count and in-flight counter are in `oss_reader::search_slices`, set by the node at each search.

## Review

Two independent subagent reviews, briefed with the code and three options (the adaptive search as built, an up-front estimated-matches gate, not building it), not a conclusion, both returned approve with changes. Applied before this ADR was accepted:

- the number of slices is asked when the search hands its segments on, not when it starts (both: the idle-core count was stale by the time of the split);
- the rest is claimed one segment at a time in document order by the collectors, the search's own thread among them, not dealt in advance (a busy pool that starts a slice late then claims nothing and the search never waits for it);
- the slice count is capped by `size_of::<Hit>() / size_of::<ScoreDoc>()`, because a search reserves one `Hit` of bytes per window hit and the extra windows must fit in that (both: memory was unreserved);
- the tests assert that searches did split, and that short ones did not;
- an escalation is skipped when any segment does not state its document count (the projection would be wrong).

Not done, and why: the statics (`max_slices`, the two timings) stay process-wide. One node runs per process; passing the count through every search entry point touches dozens of call sites for no change in behaviour. The two timings are constants a test can override. Fairness between tenants is not addressed: a tenant with many segments and heavy queries can take the idle cores ahead of a small tenant, which is why the default is 1. Slices run on rayon's global pool; whether a slice blocks it on cold reads was not traced, which is a reason to measure on a store with request latency before any default change. Both reviews asked for the flip criteria below.

## Before the default changes from 1

A run on 16 vCPUs with the spread of three repeats, one on a store with request latency (cold segments), a mixed load of many tenants' searches with p99 of the small ones unchanged, peak memory and thread counts, and a look at whether the node's search slots and queue should count a split search's extra threads.

## Update: field-sorted searches

A field-sorted search without `track_scores` takes the same hand-off: lucene-search's `search_sorted_escalating` searches the first segments with one collector, then, once the clock and the projected time left say so, deals the rest to the idle cores and merges the parts as the sliced sorted search does. Deciding up front was measured and dropped: neither the shard's size nor the term dictionaries' estimate of the matches told a heavy sort from a pruned cheap one. Aggregations are decided in [ADR 0174](0174-metric-and-histogram-aggregations-split-across-idle-cores-behind-a-setting.md).
