# `profile: true` on a search

## Serves

The goal "measure where search time goes": a caller asks one search where its time went and is told, in the response, whether it was coordination, the shards, the merge, or waiting on the object store. Supersedes the `profile: true` refusal of [search-body-profile-stats](../search-body-profile-stats/SPEC.md). The always-on series of the same numbers are in [prometheus-metrics](../prometheus-metrics/SPEC.md) AC-8 to AC-10.

## Change

`"profile": true` in the body of `_search` (over one index, several, an alias, or a point in time) adds a `profile` member, last in the response:

```
"profile": {
  "shards": [],
  "serverless": {
    "took_in_nanos": N,
    "source": "memory" | "store" | "cold_open",
    "coordinate_in_nanos": N, "shard_wait_in_nanos": N, "reduce_in_nanos": N,
    "store": { "get": N, "get_range": N, "head": N, "bytes_read": N,
               "time_in_nanos": N, "coordinate_time_in_nanos": N },
    "shard": { "count": N, "time_in_nanos": N },
    "open": { "count": N, "time_in_nanos": N },
    "recheck": { "count": N, "time_in_nanos": N }
  }
}
```

The numbers are the request's own tally on this node ([prometheus-metrics](../prometheus-metrics/SPEC.md)). `coordinate` is the time before the fan-out over shards, `shard_wait` the fan-out, `reduce` the rest up to the point the hits are rendered (the write of the response is after it). `store`, `shard`, `open` and `recheck` are thread time summed over every thread that worked for the request, so they overlap each other and can exceed the wall time. `source` is the furthest the request went: `cold_open` if it opened a shard, `store` if it read the object store, else `memory`.

`profile.shards` is an empty array: stock's per-shard Lucene query tree is not built, so a client that walks it finds nothing. A search without `profile: true` is unchanged, and `profile: false` still reads and changes nothing. A profile in an `_msearch` item or a `_search/template` request is refused (400, "not supported by this node yet"): their tally is shared by items.

## Acceptance criteria

- AC-1: `"profile":true` is read; `false` and absent are the default and change nothing.
- AC-2: over one shard and over several, a profiled search answers the hits it answers without `profile`, plus a `profile.serverless` with the members above and `profile.shards` an empty array; the response is one valid JSON object.
- AC-3: the first search of a shard on a fresh node answers `source: "cold_open"` with store reads, bytes and an open counted; the next answers `source: "memory"` with none.
- AC-4: a search without `profile: true` has no `profile` member.
- AC-5: a profile in an `_msearch` item answers that item 400.

## Test plan

- AC-1: `profile_true_is_read_and_false_is_the_default` (`crates/reader/src/dsl/source_tests.rs`).
- AC-2 to AC-4: `a_profiled_search_says_where_its_time_went` (`crates/node/tests/search_time_split.rs`, a booted node) and the splice and stream tests in `crates/node/src/search_profile.rs`.
- AC-2, AC-5: `a_profile_in_an_item_is_refused_and_a_profiled_search_names_where_its_time_went` (`crates/node/tests/it/msearch.rs`).

## S3 request budget

None added: the tally exists for every search ([prometheus-metrics](../prometheus-metrics/SPEC.md)); building the member is a small string for a search that asked.

## Switch

None: a search that does not ask pays nothing for it.

## Risks

A profile's `reduce` ends before the response is written, so it undercounts the write of a large response. The numbers are of this node: a search that waits on another node (a writer's freshness check or tail fetch) shows that wait in its coordinate or shard time, not under that node's name; per-node legs are a later slice.
