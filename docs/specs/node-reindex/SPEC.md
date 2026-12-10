# Reindex between two indexes of a writer node, with an optional Painless script

## Serves

R14.6's script gap and the reindex API: `POST /_reindex` copies the documents a `source.query` matches in one index into another, optionally through a Painless script. On the walk of [node-delete-by-query](../node-delete-by-query/SPEC.md) and the script runner of [node-update-route](../node-update-route/SPEC.md). A script is served only with `serverless.scripting.painless.native_compile` on; a request with a script and the switch off is 501 before any search.

## Change

- `oss-node`: `POST /_reindex` takes `source.index` and `dest.index` (one concrete index each), `source.query` (default `match_all`), `dest.op_type` (`index`, the default, or `create`), `script` (optional), `conflicts` and `max_docs`. The walk finds the source's hits; for each one the change reads the document from the source (a realtime get on the shard its id routes to), runs the script over `ctx._source`, `ctx.op`, `ctx._id`, `ctx._index` and `ctx._version` when there is one, and writes the document to the destination under the same `_id`: `ctx.op` of `index` writes, `noop` or `none` writes nothing, `delete` deletes the destination's document of that id.
- `op_type: create` makes an existing destination document a version conflict. The write does not carry the source's sequence number: a reindex copies what the read returned.
- The answer counts `total`, `created`, `updated`, `deleted`, `batches`, `version_conflicts` and `noops`.
- Parameters: `conflicts` (body or query string: `abort` or `proceed`), `max_docs` (body or query string), `refresh`, `timeout`, `scroll_size`; refused 400: `slices` below 1 or above `serverless.reindex.max_slices`, `requests_per_second` other than -1, any other body or `source` or `dest` field (`remote`, `_source`, `slice`, `size`, `routing`, `pipeline`, `version_type`), a source or destination that is a list, a pattern or missing, a script `id`, and a source that is the destination.
- A script that does not compile, is not run as Painless runs it, or throws fails the request 400 `script_exception`; documents already written stay written.
- Not served: changes the script makes to `ctx._id`, `ctx._index`, `ctx._routing` and `ctx._version` (the write keeps the source's id and goes to `dest.index`), custom `_routing`.

## Acceptance criteria

- AC-1: the documents the source query matches are written to the destination with the same ids and sources, the source stays, and the answer counts `total` and `created`; documents not matched are not copied.
- AC-2: with a script, `ctx._source` edits are what the destination holds, `ctx.op = 'noop'` writes nothing and counts `noops`, and `ctx.op = 'delete'` deletes the destination's document and counts `deleted`.
- AC-3: with `dest.op_type: create` a document the destination already has is a version conflict: with `conflicts=abort` the answer is 409 naming it, with `proceed` it is 200, counted, and the walk goes on; without `create` it is overwritten and counted `updated`.
- AC-4: `max_docs` bounds the documents written.
- AC-6: with `serverless.reindex.bulk_docs` above 1 (default 500) a page's hits are written in bulks of at most that many documents (and about 4 MiB of source), not one write each: 250 hits in bulks of 100 cost at most a twentieth of the log PUTs of one at a time, and every document is copied. At 1 each hit is its own write, as before.
- AC-7: items the node refuses with a 429 are written again after a wait that doubles from `serverless.reindex.retry_backoff_millis` (500 ms, at most 30 s), up to `serverless.reindex.max_retries` times (11); each retry is counted in `retries.bulk`; with 0 retries the 429 fails the reindex, and a cancel ends a wait.
- AC-8: a bulk keeps each hit's answer in order across bulk boundaries: no-op, deleted and written hits mixed over bulks of 4 are counted and land as a one-at-a-time copy would.
- **AC-9** `slices` (an integer or `auto`) runs the source shards at once: each of up to `min(slices, shards)` workers takes the next shard from a shared queue, so a request of `slices=N` searches up to N shards at a time and copies exactly what one walk would; the counts, `retries.bulk` and a task's progress are the sums; a failure or a conflict abort stops the other workers at their next page. `auto` is the shard count or `serverless.reindex.max_slices`, whichever is smaller; a request above the cap or below 1 is 400; with `max_docs`, or `slices` 1, the walk is single. Other by-query requests still refuse `slices` other than 1.
- AC-5: a missing source or destination index is 404; a body that is not an object, a missing or list `source.index` or `dest.index`, a source equal to the destination, a field this node does not serve, the unsupported parameters and a script with the switch off are refused as stated; a script error is 400.

## Test plan

`crates/node/tests/server/reindex_route.rs` (rig in `by_query_rig.rs`): a real writer role and server over the emulator with the two indexes held here and the search faked as in the delete-by-query test.

## S3 request budget

Per hit: one realtime get on the source. The destination writes ride one bulk of up to `bulk_docs` hits, so they share log windows: 100 hits took 123 log PUTs one at a time and 8 in a bulk; a retry adds only the refused items' bulk. The searches are the reader's; no LIST.

## Bounds

A page is at most 1,000 hits, read one at a time and written in bulks of at most `bulk_docs` hits or 4 MiB of source (a larger document goes alone), so one bulk's sources are held at once; scripts run under ADR 0069's limits and the request body is bounded to 1 MiB.

## Switch

`serverless.reindex.bulk_docs` (dynamic, read when a reindex starts, 500, at most a page of 1,000; 1 is the earlier one-write-a-hit path: the rig's other tests pin it and AC-1 to AC-3 run at both 1 and 500), `serverless.reindex.max_retries` (11) `serverless.reindex.retry_backoff_millis` (500) and `serverless.reindex.max_slices` (8, 1 to 32). Otherwise none for a reindex without a script (a new route, it copies only what the caller selects); a script needs `serverless.scripting.painless.native_compile`, off by default.

## Risks

- A conflict aborting (`conflicts=abort`) stops after the bulk it is found in, so documents after it in that bulk are written; stock `_reindex` does the same per bulk.
- Slices are whole shards, taken from a shared queue: one shard holding most of the data caps the speedup near 1x (a split by `_seq_no` range is the next step and the walk's `after` already supports it). A reindex with `max_docs` runs as one walk, because its bound is one count across shards.
- A destination shard refreshed only by the last bulk of a source shard can miss writes of another slice to it; with `refresh=true` this gap, present with one walk too, is wider with slices. Unlike stock `_reindex`, the task status and the answer carry no per-slice `slices` array.
- Each slice holds one page of source and one bulk (up to 4 MiB) in memory that the write budget counts only by id bytes, so `serverless.reindex.max_slices` (default 8, at most 32) bounds the memory.
- The destination write is not conditional on the source's version: a source document changed between the search and the read is copied as the read saw it, as OpenSearch's scroll-based copy does.
