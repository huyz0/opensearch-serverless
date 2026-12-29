# Index `_segments`

## Serves

Stock compatibility for `GET /_segments` and `/{index}/_segments` (`RestIndicesSegmentsAction` at 3.10.0). Operators and tools read it to see each shard's segments. It answered 400 "no handler found". The segments come from each live shard's commit manifest, one register GET per shard, as `_cat/segments` reads them ([cat-segments](../cat-segments/SPEC.md)).

## Change

- The names are the ones `_cat/indices` takes; no name means every index. A name that does not exist gets 404, unless `ignore_unavailable=true`.
- The answer has stock's shape:
  - `_shards` (`total`, `successful`, `failed`);
  - `indices`, and in each index `shards`, keyed by shard number. Each shard is one copy:
    - `routing`: `state` `STARTED`, `primary` `true`, `node` `null`, because no node owns a shard;
    - `num_committed_segments` and `num_search_segments`: both the commit's segment count;
    - `segments`, keyed by name. Each segment has `generation`, `size_in_bytes`, `memory_in_bytes` 0, `committed` and `search` `true`, and `compound`.
  
  An index with no shard to draw is left out, as stock leaves it out.
- **Differs:**
  - A segment's `num_docs` is drawn only for a shard of one segment whose manifest records its live count, and `deleted_docs` and `version` are not drawn. A segment's counts and Lucene version are in its own files, one read each, as for `_cat/segments`.
  - A shard that has published nothing has no entry.
  - A shard whose commit does not read is counted in `_shards.failed`, without stock's `failures` list.
  - `verbose` is accepted, and changes nothing.
  - A prefix pattern reads each match's descriptor, as `_cat/segments` does: at most one LIST page, and the shard bound stops it after 100 shards.
- At most 100 shards are read in one request. Past that the request is refused 400 `too_many_shards` before any commit is read. Past 5,000 segments it is refused 400 `too_many_segments`, as `_cat/segments` is.
- With security on, `/{index}/_segments` is the index's `indices:monitor/segments` action. `/_segments` needs `all_access`, as `/_stats` does.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: over index `logs` with two shards, one whose commit holds segments `_0` (`.cfs`, `.si`) and `_1` (`.si`, `.doc`) and one that has published nothing, `GET /logs/_segments` answers:
  - `_shards` with `total` 2, `successful` 2 and `failed` 0;
  - for shard `0`, one copy with `routing.state` `STARTED`, `routing.primary` true, `num_committed_segments` 2, and segments `_0` (generation 0, compound true, its bytes) and `_1` (generation 1, compound false).
  
  It makes one descriptor GET and one GET per shard (`index.segments.requests`).
- AC-2: a shard of one segment whose manifest records 7 live documents draws `num_docs` 7. A shard of two segments draws no `num_docs`.
- AC-3: a shard whose commit does not parse is counted in `_shards.failed` and has no entry. An index with nothing to draw, named between two others, is left out. 100 shards are read, one GET each. Over 100 shards, the request gets 400 `too_many_shards` with no commit read. `GET /missing/_segments` gets 404, and with `ignore_unavailable=true` it gets 200.
- AC-4: 5,000 segments are drawn, and 5,001 get 400 `too_many_segments`.

## Test plan

`crates/node/tests/it/index_segments.rs`, over the cluster route rig and the emulator, publishing manifests to the commit registers.

## S3 request budget

One GET for each named index's descriptor, as `_cat/segments` makes, and one GET for each live shard's commit register, four at a time, at most 100. Nothing on a timer.

## CPU and memory

One manifest at a time for each reader, as for `_cat/segments`. The answer is reserved at 256 bytes per segment, at most 5,000 segments.
