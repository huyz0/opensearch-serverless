# Index `_recovery`, `_shard_stores` and `_cat/fielddata`

## Serves

Stock compatibility for `GET /_recovery`, `/{index}/_recovery` (`RestRecoveryAction`), `GET /_shard_stores`, `/{index}/_shard_stores` (`RestIndicesShardStoresAction`) and `GET /_cat/fielddata[/{fields}]` (`RestFielddataAction`), at 3.10.0. Operators and monitoring tools read them. Each answered 400 "no handler found".

## Change

- `_recovery` answers `{}`. No shard copy is ever recovered here: any node reads any shard from the store, so there is no peer, snapshot or local recovery to report, as `_cat/recovery` already shows (no rows).
- `_shard_stores` answers `{"indices":{}}`. Stock lists only the shards whose status is in `status` (by default yellow and red, that is, shards with an unassigned copy), and here no shard copy is unassigned.
- `_cat/fielddata` has stock's columns (`id`, `host`, `ip`, `node`, `field`, `size`, aliased `h`, `n`, `f`, `s`) and no rows. No node keeps field data on the heap: doc values are read from the segment.
- A literally named index (or alias) that does not exist gets 404 `index_not_found_exception`, as stock answers, unless `ignore_unavailable=true`. A prefix pattern or `_all` is never expanded, because its matches would change nothing in the answer.
- **Differs:**
  - Stock's `_recovery`, with `active_only=false`, also lists every shard's finished recovery: the store it started from, its timings and its file counts. There is none here to list.
  - `_shard_stores?status=green` lists no store either, since no node holds a copy of a shard. Any `status` value is accepted.
- With security on, `/{index}/_recovery` is the index's `indices:monitor/recovery` action and `/{index}/_shard_stores` is `indices:monitor/shard_stores`. The index-less forms need `all_access`, as `/_stats` does. `_cat/fielddata` is the nodes stats action, `cluster:monitor/nodes/stats`.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: over index `logs`, `GET /logs/_recovery` and `GET /_recovery` answer `{}`, and `GET /logs/_shard_stores` and `GET /_shard_stores?status=green` answer `{"indices":{}}`. The named forms make one descriptor GET and nothing else.
- AC-2: `GET /missing/_recovery` and `GET /missing/_shard_stores` get 404. `GET /missing/_recovery?ignore_unavailable=true` answers `{}`. `GET /_recovery`, `GET /_shard_stores?status=green`, `GET /logs*/_recovery` and `GET /_all/_shard_stores` make no store request.
- AC-3: `GET /_cat/fielddata?v` answers the header `id host ip node field size` and no rows; `h=n,f,s` draws the columns by alias. It makes no store request.
- AC-4: with security on, the rows hold the actions above.

## Test plan

`crates/node/tests/it/recovery_shard_stores.rs`, over the cluster route rig and the emulator. The rule test is in `crates/node/src/security_authz/tests.rs`.

## S3 request budget

One GET for each literally named index's descriptor, to tell a missing index apart (an alias reads its members' records, as `_cat/indices` reads them). No request for a pattern, `_all`, no name, or `_cat/fielddata`.

## CPU and memory

Constant answers. Each named index's record is read and dropped one at a time.
