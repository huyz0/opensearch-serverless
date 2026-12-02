# Stock index maintenance calls answer as no-ops

## Serves

The stock compatibility sweep (2026-12-02): client test suites, ops scripts and index lifecycle tooling call `_flush`, `_forcemerge` and `_cache/clear` after writing. All three answered 404, so a script that flushes before it reads stopped there.

## Change

- `oss-node` gains `maintenance_route`: `POST|GET /{index}/_flush`, `POST /{index}/_forcemerge` and `POST /{index}/_cache/clear` and `POST /_cache/clear` answer stock's body, `{"_shards":{"total":N,"successful":N,"failed":0}}` with `N` the index's shard count (0 index-less), and do nothing. The index is looked up as `_refresh` looks it up; an unknown one is 404 `index_not_found_exception`.
- Each has nothing to do here. A flush makes acknowledged writes durable, and they are durable at the acknowledgement, in the node's write log. The writer already runs its bounded tiered merge after every commit, and a merge down to `max_num_segments` would rewrite and put again a whole shard's bytes at one call's request. Every cache is keyed by an immutable blob name, so none is stale, and dropping one only buys re-reads.
- Each checks its parameters as stock's REST action parses them: a boolean other than `true`, `false` or empty is 400 ("Failed to parse value [x] as only [true] or [false] are allowed."), and `_forcemerge`'s `max_num_segments` must be an int ("Failed to parse int parameter [max_num_segments] with value [x]"); any int is taken, and `only_expunge_deletes` beside it is taken, as stock takes them. `wait_for_completion=false` answers the same `_shards` body, not a task, since nothing runs. `ignore_unavailable`, `allow_no_indices` and `expand_wildcards` are taken and change nothing; one index is named, as `_refresh` names it.
- `/_flush` and `/_forcemerge` without an index are refused with 501 `not_implemented`: their count would need every index, and `/_refresh` has no index-less form either.
- With security on, the index forms need `indices:admin/flush`, `indices:admin/forcemerge` and `indices:admin/cache/clear` on the index, and the index-less forms `all_access`.

Decided by two design reviews and a tie-break (2 of 3 for the no-op; one reviewer proposed running the refresh path, which the tie-break found costs a `segments_N` upload, a manifest PUT and a register CAS on every call, even for a clean shard, and opens an unopened shard). No switch: the old behaviour was a refusal, and the new one makes no store request.

## Acceptance criteria

- AC-1: each of the four index forms, with each stock parameter, answers 200 and the index's shard count as `total` and `successful`, writes no blob and asks no shard's owner anything; `POST /_cache/clear` answers a count of 0.
- AC-2: an unknown index is 404 `index_not_found_exception` on each.
- AC-3: a boolean parameter other than `true`, `false` or empty, and a `max_num_segments` that is not an int, are 400 with stock's reasons; `max_num_segments` 0 or -2 beside `only_expunge_deletes` is answered 200; an unknown parameter is 400.
- AC-4: `/_flush` (POST and GET) and `POST /_forcemerge` are 501 `not_implemented`.
- AC-5: with security on, each route has the rule above.

## Tests

`crates/node/tests/server/maintenance_route.rs` over a real server socket and the emulator, whose routes fail the test if any shard's owner is asked; the authorization unit tests for the rules.

## S3 request budget

`_refresh`'s index lookup and nothing else: no request when the index's descriptor is cached, one descriptor read when it is not (an unknown name is never cached, so each call for one reads it). CPU: one fixed body.

## Risks

A caller that force-merges to one segment to shrink an index sees no change in size; the compatibility page says so.
