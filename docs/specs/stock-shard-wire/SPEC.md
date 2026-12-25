# Stock shard wire: bulk and get

## Serves

Phase 2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node in a stock cluster reads and writes the shard-level write and get messages Java nodes send. This spec covers bulk and get, and the pieces every family shares; the search phases and the aggregation results have their own specs in `docs/specs/stock-shard-wire-search/` and `docs/specs/stock-shard-wire-aggs/`, and code in this crate's `search/` and `aggs/` modules.

## Change

A new crate, `oss-stock-wire` (layer 2, sans-IO, depends only on `oss-transport`), with codecs at wire 3.10.0 (`WireVersion::SHELL`) for:

- `indices:data/write/bulk[s]`, `[s][p]` and `[s][r]`: `BulkShardRequest` with its `ReplicatedWriteRequest` and `ReplicationRequest` fields, the `ConcreteShardRequest` (target allocation id, primary term) and `ConcreteReplicaRequest` (global checkpoint, max seq no of updates or deletes) wrappers, `BulkItemRequest` with `IndexRequest`, `DeleteRequest` and `UpdateRequest` items, `BulkShardResponse` with `BulkItemResponse` (index, delete and update results, failures) and `ReplicationResponse.ShardInfo`, and the replica's `ReplicaResponse` (local and global checkpoints).
- `indices:data/read/get[s]`: `GetRequest` and `GetResponse` (`GetResult`, `DocumentField`).
- `indices:data/read/mget[shard][s]`: `MultiGetShardRequest` and `MultiGetShardResponse`.
- Shared by every family: `ShardId`, `TimeValue`, `DocValueFormat`, `DocumentField`, and the generic values (`StreamInput.readGenericValue`) carried in fields, script params, sort values and aggregation metadata, for every type id stock 3.10.0 reads, the geo point and scripted average it registers included; any other id is refused by its number.

Not changed: no wiring into `oss-node` (the stock-mode thread does that under the `stock` feature), no handler, no new action registered on any node. A serverless `oss-node` build (no `stock` feature) does not compile this crate, and no request count changes; a workspace build and its tests do.

## Acceptance criteria

- AC-1: every request and response recorded from stock 3.10.0's own classes (`tests/fixtures/`, written by `fixtures/stock-wire/ShardWireRecordings.java` against the 3.10.0 jars) decodes, and re-encodes to the same bytes. The set holds at least: a shard bulk with index (with and without routing, pipeline, if_seq_no, op type create), delete and update (doc, upsert, inline script) items, at `[s]`, `[s][p]` and `[s][r]` with primary responses set; a shard response with success, failure, noop and update-with-get items; a get request with routing, preference, stored fields, version and source filtering; get responses found (source and fields) and not found; an mget shard request of 3 items and a response with an item failure.
- AC-2: typed values built in Rust (not decoded) encode to the recorded bytes, so Java's own constructor reads what Rust writes: a shard bulk with a null and an other-index item, the primary phase's wrapper, a get request, a missing document's get result, a generic map, a format and an exception. The responses carrying Java exceptions keep the exception's bytes, so their remaining fields are held by the field assertions of AC-1.
- AC-3: an unsupported variant is refused with `Error::Unsupported` naming it, never mis-decoded: an unknown `DocWriteRequest` type byte, an unknown generic value type id, an unknown `VersionType`, `OpType` or `RefreshPolicy` value, an unknown script type, an index request carrying extra field values (experimental in 3.7, not ported), a shard bulk with no shard id, and an exception whose own fields are not ported.
- AC-4: every proper prefix of every recording from Java's classes, and every single-byte change of the first 64 bytes of each, decodes to a value or an error, never a panic; a count larger than the bytes left is refused before anything is allocated for it.
- AC-5: `scripts/check-port-map.py`, `scripts/check-layering.py`, `scripts/check-crate-layout.py` and `scripts/check-module-size.py` pass with the crate in the tree, every source file under 500 lines.
- AC-6: generic values of every core type id, and every core `DocValueFormat`, recorded from Java's `writeGenericValue` and `writeNamedWriteable`, decode and re-encode to the same bytes; a type id stock 3.10.0 does not read (29 and above, or below -1) and a plugin's format name are refused by id or name.
- AC-7: every bulk and get data message that a live three-node stock 3.10.0 cluster sent between its nodes (`fixtures/stock-3.10.0/three-nodes`, recorded by `scripts/stock-rig`) decodes from its frame's message, at wire 3.10.0, with nothing left over, and re-encodes to the same bytes. A bulk or get action this crate has no codec for fails the test. `bulk[s]`, `bulk[s][r]`, `get[s]` and `mget[shard][s]` each have at least one request, and every request was answered, not refused. Each answer agrees with its request: a shard bulk answers one item per item sent; a replica answers with the global checkpoint the primary sent it and a local checkpoint at or past it; a get returns the id it was asked for; a multi-get answers each location and id it was asked for.

## Test plan

- AC-1, AC-2: `crates/stock-wire/tests/` reads each fixture row, decodes it, compares to the expected fields the recorder printed beside the bytes, and re-encodes. A wrong field order or a missed version gate fails the byte comparison.
- AC-3: unit tests per refusal; each would otherwise read the next field from the wrong offset.
- AC-4: a loop over prefixes and flips of every fixture.
- AC-5: the tree checks.
- AC-6: `crates/stock-wire/tests/` replays the generic value and format recordings; unit tests cover each refusal.
- AC-7: `crates/stock-wire/tests/live_frames.rs` reads each recorded frame with `oss_transport::frame::decode` and round-trips its message.

## Exceptions inside messages

Bulk and multi-get item failures carry a Java exception. `oss_transport::exception::RemoteException::read` stops at an exception type it does not know (a version conflict, a document missing), so the bytes after it cannot be found. This change teaches that reader 90 registry ids whose class adds no fields of its own at 3.10.0, found by reading each class's `StreamInput` constructor up to `OpenSearchException` (a few more fieldless ids whose classes live outside the scanned modules stay refused), among them a version conflict, a missing document and a mapping failure; a small hunk in a core crate. An exception is kept as the bytes it was read from, stack frames included, so a message re-encodes as Java wrote it. Any other id is refused by number, and so is an exception whose suppressed exceptions stop the read (the reader used to go on reading the outer exception's maps from the wrong offset).

## S3 request budget

Unchanged. The crate makes no store request and is not compiled into a serverless node.

## Switch

None for this slice: nothing calls the codecs yet. `oss-node` will depend on the crate only under its `stock` feature, off by default (ADR 0218, section 6).

## Risks

- **A version gate read wrong.** The recordings come from the 3.10.0 jars at 3.10.0's version, so a gate that differs fails AC-1. Other versions are out of scope: the transport accepts only `WireVersion::SHELL`.
- **Generic values.** Every id stock reads is ported, but a plugin could register another id in `WriteableRegistry`; such a value is refused by id, so the message fails rather than answering a wrong value. Values nested deeper than 64 are refused, where stock allows 1,000.
- **Recording drift.** The AC-1 fixtures are recorded from Java's classes. AC-7 holds the codecs against frames captured off a live 3.10.0 cluster, but those carry only what that run sent: 61 index items, two found documents and one missing document. Deletes, updates and item failures rest on AC-1. So does `bulk[s][p]`, which crosses the wire only when a relocated primary forwards a request, and so do compressed frames, since the rig records none.
