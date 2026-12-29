# `_cat/indices` document columns from each live commit

## Serves

Stock compatibility for `_cat/indices`' `docs.count`, `docs.deleted`, `pri.docs.count` and `pri.docs.deleted` (compat report S-25, G-61). [cat-store-size](../cat-store-size/SPEC.md) left the counts out until the commit manifest carried one; it does ([ADR 0111](../../adr/0111-a-commit-manifest-carries-its-live-document-count.md)).

## Change

- The index table gains the four columns (aliases `dc`, `docsCount`, `dd`, `docsDeleted`). None is drawn unless `h` names it or a glob matches it; the default columns are unchanged, so a plain `_cat/indices` makes no shard read.
- When one is drawn, or `s` sorts by one, each row's `docs.count` is the sum of the live document counts its shards' commit manifests record: the same register GET a shard as the size columns, four at a time, and one read serves a size and a count together. A shard that has published nothing counts 0.
- A row any of whose shards cannot be read, or whose manifest records no count (written by a node before the key existed, or by a split or hand-over), is `null`: a sum is never short.
- `docs.deleted` is 0: a manifest records live documents only. `pri.*` equals the plain column: there are no replicas.
- The 100-shard bound and the `too_many_shards` refusal are the size columns' ([cat-store-size](../cat-store-size/SPEC.md)).
- **Differs:** nested child documents are counted, so a count over an index with nested objects reads high against stock's `_count`-style figure (as ADR 0111 records); `docs.deleted` is never above 0. Stock's order of default columns (`docs.count` after `rep`) is not followed: the columns are optional and named by `h`.

No switch: the old behaviour was a silent omission of a column nobody could ask for; the default cost is unchanged.

## Acceptance criteria

- AC-1: over three indices, one of two published shards (7 and 5 live documents), one with nothing published and one whose manifest records no count, `h=index,docs.count,docs.deleted,pri.docs.count,dc` draws 12, 0, 12, 12 for the first, 0 for the second and `null` for the third.
- AC-2: that request costs a GET a descriptor and a GET a shard, no LIST (`cat.docs_count.requests`), and a request drawing no size or document column makes no shard read.
- AC-3: `s=docs.count:desc` orders rows by count, reading the counts even when `h` leaves them out.

## Test plan

`crates/node/tests/it/cat_docs.rs::the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard`.

## S3 request budget

Unchanged without a document column. With one: one GET a shard of the rows, at most 100, four in flight, as the size columns. LIST 0 beyond the pattern's own, PUT 0.

## CPU and memory

One manifest parse a shard. The summary is read where a count is wanted (one small vector of segments a shard, at most 100); the size-only path is unchanged. Four 1 MiB buffers, charged to the request-body pool.
