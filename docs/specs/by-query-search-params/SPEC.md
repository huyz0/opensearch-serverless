# `slices`, `preference` and `sort` on delete and update by query

## Serves

Stock-compat rows G-08 and P-14: `_delete_by_query` and `_update_by_query` answered 400 `not supported` to `slices` other than 1, `preference` and `sort`, which clients and tools send routinely (`slices=auto` above all).

## Change

- `slices` takes `auto` or a number of at least 1 (0 or text is 400 `[slices] must be at least 1 or "auto"`), as a reindex's does. For a delete or update by query the number changes nothing: the walk visits the shards one after another, so a request with `slices=5` is the same walk and the same answer without the per-slice `slices` array stock adds for a sliced run.
- `preference` is accepted and has no effect: a shard has one copy here ([point-in-time](../node-pit-route/SPEC.md) takes it the same way).
- `sort` is accepted when no `max_docs` (or `size`) limits the walk: then every matching document is changed whatever the order. With a limit, which documents the limit keeps depends on the sort, which the walk (ordered by `_seq_no`) cannot honour, so it is refused as not supported.

## Acceptance criteria

- AC-1: `slices` (number or `auto`), `preference` and `sort` without a limit run the walk and answer as without them.
- AC-2: `sort` with `max_docs` or `size` is 400 not supported; `slices=0` is 400.

## S3 request budget

None: the parameters are read and dropped.

## Differs

A sliced run's response lists each slice in `slices`; this one has none. A sort never orders the changes.
