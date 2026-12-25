# Stock shard actions: a Java coordinator reaches a Rust-held shard (M2)

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) ("Milestones, ordered for value"): a `hybrid` or `ebs` index whose shards live on Rust nodes in a stock cluster is written and searched through any node. This spec is the Rust node's side of the shard-level transport actions a Java coordinator sends the node holding a copy.

## Change

The member (`crates/node/src/stock/`, spec `stock-member`) registers handlers for the shard-level actions whose codecs `oss-stock-wire` carries, in `crates/node/src/stock/shard_actions/`, reached by one line in `stock/mod.rs`. Each handler decodes the stock request, checks it against the copy held as Java checks it, turns it into the request the serverless writer or reader serves (`oss_transport::actions::write::BulkRequest`, `read::GetRequest`, later `search_shard::Request`), and writes the engine's answer back as the stock response.

The engines are behind a port, `Shards`: the copy held for a stock `ShardId` (allocation id, primary or not, primary term from the applied state), and the bulk, get and later search calls. The shard lifecycle slice (`stock-shard-lifecycle`) implements it when it opens hybrid and ebs copies; until then the member registers `NoShards`, which answers every request with `ShardNotFoundException`, as a Java node does for a shard it does not hold.

**Part 1, writes and document reads (AC-1 to AC-7).**
- `indices:data/write/bulk[s][p]`: checked as `TransportReplicationAction.AsyncPrimaryAction` checks it: no copy held is `ShardNotFoundException`; a replica copy is `RetryOnPrimaryException`; another allocation id or primary term is `ShardNotFoundException` with Java's words (the coordinator retries on each). Index and delete items go to the writer as one bulk, in order; each outcome becomes the stock item answer: created/updated, deleted/not_found, the writer's sequence number, version and primary term (the ones `if_seq_no`/`if_primary_term` must then name); a lost condition is `VersionConflictEngineException`, mapping contention a rejection (429), any other writer refusal `IllegalArgumentException` with the writer's words. Shard info says one copy written, one successful: the writer makes the write durable in the bucket or its quorum log, and replica copies read it from there, so no replica phase is sent.
- Refused per item, by name, never sent to the writer: update items (the writer has no update; served by a later part), versioned writes other than internal match-any (`version`/`version_type`: the writer has `if_seq_no` only; match-deleted is accepted on a create, which already requires the id free), a source that is not JSON (smile, cbor, yaml) or not UTF-8, an index item with no id. An item a previous primary already aborted is answered with that failure again. A create the coordinator retries (`is_retry`) with an id it generated overwrites, as the engine's append-only path does, so a lost answer never turns into a conflict on the client's own document.
- The writer must answer one outcome per operation, in order, by id; anything else fails the request (`IllegalStateException`) rather than answering an item with another's outcome.
- `wait_for_active_shards` is not checked: the one copy written is the durable one, so the primary's own write satisfies any count stock would accept with all copies started. A client asking `all` on a hybrid index with replicas gets its answer without the replicas having been written; they read the write from the bucket.
- The engines' whole-request errors must be stock's: a copy no longer held or writable is `ShardNotFoundException` or another shard-not-available exception, which the coordinator retries (the `Shards` contract).
- `indices:data/write/bulk[s][r]`: refused by name (`IllegalStateException`): a hybrid or ebs replica takes no replica phase.
- `indices:data/read/get[s]` and `mget[shard][s]`: any copy held answers; a read through the engine with `realtime` (or `refresh`) as asked. The answer carries the source, filtered by the fetch context's includes and excludes as stock filters it, `_routing` as a meta field, and the engine's sequence number, term and version; a missing document is stock's not-found result whatever version was asked. A version asked (internal) that differs from an existing document's is `VersionConflictEngineException`. Stored fields decide the source as `ShardGetService.normalizeFetchSourceContent` does (absent or naming `_source`: fetched; an empty list: not); any other stored field, external version types and a `_source` pattern with a wildcard (stock's `*` crosses dots, this filter's does not) are refused by name. A multi-get answers each item at its location, a refused item as that item's failure; a copy not available fails the whole request so the coordinator tries another copy, as `TransportShardMultiGetAction` does.

**Part 2, search shard phases (AC-8 to AC-11).** `indices:data/read/search[phase/query]`, `[phase/fetch/id]`, `[can_match]`, `[free_context]`: the query phase runs the shard's search through the reader (`search_shard::Request` from the stock source, which `oss-transport` already reads), keeps the hits in a bounded per-node context store keyed by the stock context id with its keep-alive, and answers top docs whose doc ids are positions in that context; the fetch phase answers those positions' hits; free context drops the entry. Unsupported DSL, sorts or options are a named shard failure (`QueryShardException`).

**Part 3, aggregations (AC-12).** The reader's aggregation answers written as stock `InternalAggregations` through `oss-stock-wire`'s `aggs` module, for every aggregation that module covers; any other refused by name.

**Part 4, broadcasts (AC-13).** Refresh, flush and index stats shard requests for copies held.

Not changed: anything a `serverless` node does, answers or requests; its action table (`crates/node/tests/serverless_no_stock_actions.rs` pins the new names as unknown to it). No new setting.

## Acceptance criteria

- AC-1: a primary-phase bulk Java 3.10.0 wrote (the `oss-stock-wire` recording) reaches the writer as one bulk for the shard's index name, uuid and number, each index and delete item an operation in order with its id, source, routing and `op_type=create` as a create; the answer has one item per item present, in order, with the writer's term, and shard info 1 of 1.
- AC-2: a primary-phase bulk for no copy held, for a replica copy, or under another allocation id or primary term is refused with the exception Java's primary action throws in that case (`ShardNotFoundException`, `RetryOnPrimaryException`), its message naming the mismatch.
- AC-3: writer outcomes map to stock results: created, updated (with the new version), deleted, a lost create or `if_seq_no` as `VersionConflictEngineException`, a retryable refusal as a rejection (429), another refusal with its words; refresh `true` answers forced, `wait_for` waits without forcing; update items, versioned writes (match-deleted outside a create) and non-JSON sources are refused by name per item and never reach the writer; an aborted item is answered again, unwritten; a retried create of a generated id overwrites; a writer answering short fails the request.
- AC-4: a replica-phase bulk is refused by name.
- AC-5: a get answers the engine's document, routing and term, a missing document as stock's not-found result (seq no -2, version -1) even with a version asked, the source filtered by includes and excludes or left out, a differing version as a version conflict, stored fields as stock decides the source from them (others refused by name), wildcard patterns refused, and a shard not held as `ShardNotFoundException`.
- AC-6: a multi-get answers each item at its location, a refused item as that item's failure, and fails whole when the copy is not available.
- AC-7: a truncated request to any of these actions is refused, never a panic; a member holding no copy answers each as `ShardNotFoundException`; a serverless node answers each as an unknown action.
- AC-8 to AC-11 (part 2): query, fetch, can_match and free_context as above; hits' `_seq_no`, `_primary_term` and `_version` come from the same engine the bulk answers from, so `if_seq_no`/`if_primary_term` read from a search round-trip; the context store bounded by count and bytes, entries dropped at keep-alive; a fetch for a freed or expired context is `SearchContextMissingException`; unsupported DSL a named shard failure.
- AC-12 (part 3): each aggregation `oss-stock-wire` covers, answered by the reader, decodes in a recorded-bytes round trip; others refused by name.
- AC-13 (part 4): refresh, flush and stats broadcasts answered for copies held.
- AC-14 (rig, after the shard lifecycle slice): through a Java node, `_bulk`, `GET _doc`, `_mget` and `_search` (query, sort, the aggregations covered) on a hybrid index answer equal to the same requests on a stock index with the same documents (a comparison script under `scripts/stock-rig/`); requests per operation equal a serverless cluster's (budget rows).

## Test plan

- AC-1 to AC-7: unit tests in `crates/node/src/stock/shard_actions/tests.rs` over requests decoded from `crates/stock-wire/tests/fixtures/bulk-get.txt` (Java 3.10.0's own classes) and requests built from them, against a stub engine that records what it was asked; AC-7's serverless half is `crates/node/tests/serverless_no_stock_actions.rs`.
- AC-8 to AC-13: as each part lands, over the `oss-stock-wire` search and aggs recordings.
- AC-14: a stock-rig run, ignored by default, in the evidence once the shard lifecycle slice opens copies.

## S3 request budget

Serverless: unchanged. Stock member: the handlers make no request themselves; each call to the engines costs what the same request costs on a serverless node (the writer's bulk, the reader's get and search), checked by AC-14's budget rows.

## Switch

None: the handlers exist only in a `stock` build's member, and answer only for copies the shard lifecycle opens.

## Risks

- Dynamic mapping: the serverless writer keeps new fields in its own descriptor; the stock cluster state's mapping does not learn them (a Java primary sends a mapping update to the manager first). `GET _mapping` through a Java node can lag the documents; the stock catalog and lifecycle slices decide whether to publish mapping updates.
- Terms and versions answered are the writer's (always at least 1, as stock reads a term), not the stock primary term, so a client's `if_primary_term` round-trips through the writer; a stock-only tool comparing the term with `_cat/shards` would see a different number.
- `_shards.total` in a bulk answer is 1 where a stock index with replicas says 1 plus the replicas; AC-14's comparison allows for it.
- Handlers run on the transport worker, as the serverless node's own shard handlers do.
