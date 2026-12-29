# `_cat/indices` size columns from each live commit

## Serves

Stock compatibility for `_cat/indices`'s `store.size` and `pri.store.size` ([cat-columns](../cat-columns/SPEC.md) gave the table `h` and `s`). Decided by two independent design reviews, which both chose to read sizes from each shard's live commit manifest, only when asked and within a bound, and to leave doc counts out until the shared manifest format carries one (a format change with the Java shell, needing its own ADR).

## Change

- The index table gains `store.size` (aliases `ss`, `storeSize`) and `pri.store.size`. Neither is drawn unless `h` names it or a glob matches it; the default columns are unchanged.
- When one is drawn, each row's value is the sum of the file lengths its shards' live commit manifests record: one register GET a shard (a bucketed member's from its bucket's manifest), four at a time. A shard that has published nothing counts 0.
- A row any of whose shards cannot be read, whose manifest does not parse, records a file without a length or does not fit the 1 MiB read buffer, or whose member is not in its bucket, is `null`: a sum is never short. An index laid out in units (a `unit_layout`) sums its live units, never a retired or pending one; one whose layout does not read is `null` and reads nothing.
- Past 100 shards across the rows, the request is refused with 400 `too_many_shards` before any commit is read.
- `bytes` (`b`, `k`/`kb`, `m`/`mb`, `g`/`gb`, `t`/`tb`, `p`/`pb`) draws whole units; without it a size is drawn as `ByteSizeValue.toString` does (`2.9kb`, one decimal cut, none when 0). Another unit is 400, checked only when a size is drawn.
- `pri.store.size` equals `store.size`: there are no replicas.

## Acceptance criteria

- AC-1: with a size column named, each row is the sum of its shards' recorded lengths, 0 for nothing published, and `null` for a shard whose register does not hold a manifest; `bytes=b` draws the bytes and an unknown unit is 400.
- AC-2: a table drawing a size makes a GET a descriptor and a GET a shard (the `cat.store_size.requests` budget), and one drawing none makes no shard read.
- AC-3: past 100 shards the request is 400 `too_many_shards` after the pattern's LIST and the descriptor reads alone (the `cat.store_size_refused.requests` budget); at or under it, it is answered.
- AC-4: a size is drawn as stock draws one, and the size columns are drawn only when `h` names them, an alias or a glob.

- AC-5: `s` on a size column orders rows by bytes (`5mb` above `2.9kb` above `10b`), reading the sizes even when `h` leaves them out, and a sort by another column reads none.
- AC-6: an index with a `unit_layout` sums its live units alone, a GET each, and one whose layout does not read is `null` with no shard read; a page of `_list/indices` draws the sizes; `bytes` is checked only when a size is drawn.

## Test plan

`crates/node/tests/it/cat_routes.rs` (AC-1 to AC-3, AC-5, AC-6), `crates/coordinator/tests/it/cat.rs` (AC-4).

## S3 request budget

Unchanged without a size column. With one: one GET a shard of the rows, at most 100, four in flight; the descriptors' GETs come first, so a size is a second dependent round on this path, accepted because it is asked for and bounded.

## CPU and memory

One manifest parse a shard, keeping only the running sum. Four 1 MiB read buffers, charged to the request-body pool before they are made.

## Risks

- A bucketed member's size reads its bucket's manifest once a member; members sharing a bucket read it again (bounded by the 100 reads). Not covered by a test here: no test encoder of a bucket manifest with a member's commit is at hand.
- `ByteSizeValue`'s wording is taken from the Java source, not a recorded OpenSearch.
