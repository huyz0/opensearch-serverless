# `_cat/segments`

## Serves

Stock compatibility for `GET /_cat/segments` and `/_cat/segments/{index}` (`RestSegmentsAction` at 3.10.0), which operators read to see how many segments a shard holds and how large they are. It answered 400 "no handler found". A row is a segment of a shard's live commit, read from the shard's commit manifest, one register GET a shard, as `_cat/indices`'s size columns read it ([cat-store-size](../cat-store-size/SPEC.md)).

## Change

- The names are those `_cat/indices` and `_cat/shards` take (a name, a list, a prefix pattern, an alias; none for every index). A row is a segment of each live shard's commit: `index`, `shard`, `prirep` (`p`: every shard is a primary), `ip` and `id` (empty, and not drawn by default: no node owns a shard), `segment` (its name, `_0`), `generation` (the name's base-36 number), `size` (the bytes of its files, with `bytes`), `size.memory` (0: nothing is held for a segment), `committed` and `searchable` (`true`: a live commit is both), `compound` (whether it has a `.cfs`), in segment order within a shard. Stock's columns and aliases are taken by `h` and `s`.
- `docs.count`, `docs.deleted`, `version` and `ip` are drawn only when `h` names them. **Differs:** stock draws them by default. A segment's document counts and Lucene version are in its `.si` file and in `segments_N`, a read each, so the default table makes none of those reads. In this change, `docs.count` is the commit's live documents for a shard of one segment whose manifest records them, and empty otherwise; `docs.deleted` and `version` are empty. Reading them, capped, is a follow-up the design reviews chose (B, opt-in).
- At most 100 shards are read a request, as for `store.size`; past that it is refused 400 `too_many_shards` before any commit is read. A shard whose commit does not read has no rows. Past 5,000 segments, `_cat/shards`'s row bound, it is refused 400 `too_many_segments` before any row is built. `bytes` is read only when `size` is drawn.
- With security on, the route has no row and needs `all_access`, as `_cat/shards` does.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: over an index with a shard of segments `_0` (`.cfs`, `.cfe`, `.si`) and `_1` (`.si`, `.doc`, `.liv`), and a shard that published nothing, `GET /_cat/segments/logs?v` answers the default header `index shard prirep segment generation size size.memory committed searchable compound` and two rows: `_0` generation 0 compound true, `_1` generation 1 compound false, with each segment's summed bytes.
- AC-2: the request costs a GET for the descriptor and a GET a shard, no LIST (`cat.segments.requests`).
- AC-3: `h=i,s,seg,g,si,dc&bytes=b&format=json` draws the columns by alias, one row a segment, `dc` the commit's docs for a one-segment shard and empty for a shard of two; `s=size:desc` orders by bytes; a bad `bytes` is refused only when `size` is drawn.
- AC-4: 100 shards are read, a GET each; past 100 shards the request is refused 400 `too_many_shards` with no commit read.
- AC-5: 5,000 segments are drawn, and 5,001 are refused 400 `too_many_segments`.

## Test plan

`crates/node/tests/it/cat_segments.rs` over the cluster route rig and the emulator, publishing manifests to the commit registers; the segment grouping's unit test in `crates/meta/src/commit_segments.rs`.

## S3 request budget

A GET a named index's descriptor (as `_cat/shards`), a GET a live shard's commit register, four at a time, at most 100. No LIST beyond a prefix pattern's page, and nothing on a timer.

## CPU and memory

One manifest at a time a reader (1 MiB buffers, four readers, as `store.size`); at most 5,000 rows, refused past that before any is built.
