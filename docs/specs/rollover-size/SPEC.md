# Spec: rollover size conditions

Compat report G-37: `max_size` and `max_primary_shard_size` answered 501 with the reason that no size is reachable without a walk over an index's blobs. That reason was wrong: each shard's live commit manifest records its files' lengths, one register GET a shard, as `_cat/indices` `store.size` and index `_stats` already read them. ISM, Logstash and Beats roll over by size.

Two independent reviews (2026-12-05), briefed with the code and the options and not the conclusion, both chose to serve the conditions from the commit manifests, capped at 100 shards, refusing when a size is unknown.

## Acceptance criteria

- AC-1: `max_size` is met when the sum of the committed file lengths of the old index's shards is at least the value, and `max_primary_shard_size` when the largest shard's is. A value is a number, whole or with a fraction, and a unit `b`, `kb`, `mb`, `gb`, `tb` or `pb` (any case); a value without a unit or that is not a size is 400 `malformed_body`.
- AC-2: the answer's `conditions` names them `[max_size: 5gb]` and `[max_primary_shard_size: 50gb]`, the value printed in the largest unit it reaches with one truncated fraction digit (`1100b` prints `1kb`).
- AC-3: the shards' commits are read once for all the size conditions of a request, one register GET a shard, no LIST, and only when a size condition is named (the row `rollover.size.requests`).
- AC-4: a shard that has published no commit, whose commit cannot be read, or whose manifest records no file lengths refuses the request 501 `unsupported_condition`, never a short sum; an index of more than 100 shards refuses 400 `too_many_shards`. A refused rollover creates nothing.
- AC-5: `max_size_bytes` and other names stay 400 `unknown condition`.

## Not covered

The size is the committed state: documents written but not yet committed are not counted, so a roll fires late and never early. `max_primary_shard_docs` is not a condition here. The size printed in `conditions` follows the shell's rounding from memory and is not re-recorded against stock.

## Cost

One register GET a shard of the old index, at most 100, in a loop that reuses the rollover's one buffer; the commits are read after the old index's descriptor, a dependent round off the query path.
