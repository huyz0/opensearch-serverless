# Peer blob copy

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), the peer half of the `ShardCopier` plug: a node copies a shard's immutable blobs from a peer's local copies over the node transport, instead of from S3. It builds on [shard-copy](../shard-copy/SPEC.md): the copier is the existing `RelayCopier`, whose source is now a peer.

**Changed by [extent-copy](../extent-copy/SPEC.md):** the handler serves only held extents, in place of keys under copied prefixes.

## Change

- Wire messages `internal:serverless/copy/blob_read` (`oss_transport::actions::blob`): a request names a key, a start and a length of at most 1 MiB (0 asks for the length alone); the answer is the bytes and the object's length, not found, or a range past the end. Only Rust nodes speak it.
- `oss_node::peer_blob::PeerBlobStore`: a read-only `BlobStore` over one peer. A GET becomes ranged reads of at most the caller's buffer and at most 1 MiB, in order, each handed to the sink as it arrives. A HEAD is a read of length 0. Writes, deletes, listings and registers are refused with `Denied` and send nothing. Its meter is its own and counts peer calls, never S3 requests.
- `oss_node::peer_blob::BlobReadHandler`: answers the action from the node's local `FsStore`, only for keys under the copied prefixes, each ending in `/`. Any other key, and a key the store cannot name (`..`, an empty part), answers not found, so a peer never reads a manifest, a register or a key outside the copies. The bytes stream from the file into the answer through a buffer of at most 64 KiB, reserved with the answer's length from the transport memory pool first; an answer the pool cannot hold is refused with `TOO_MANY_REQUESTS`. A local read that fails or changes length mid-answer fails the call, and the server drops the partial answer. What the transport server copies after the handler returns is bounded by its worker count, as for every action.
- The asking side reads the reply in place (`TransportPeer::call_with`), with no copy. A missing reply (peer gone, timed out, busy, or a Java node refusing the action) is `Unavailable`; telling these apart is for the failover between peers, with the holdings records.
- The messages have no room to grow by design: any change, such as a per-chunk checksum, takes a new action name. Integrity is end to end, by the checksum `Blob` will carry.

What does not change: no blob format, no S3 request, no setting; the node does not register the handler or build the store yet (the node wiring follows behind `serverless.store.local_copy.enabled`, default off).

## Acceptance criteria

- AC-1: the request and the answer round-trip through their writers and readers for every outcome, and a request for more than 1 MiB, or an answer whose bytes exceed what was asked, is refused when read.
- AC-2: `RelayCopier` with a `PeerBlobStore` source copies blobs held by a peer's `FsStore` into a second `FsStore`, byte for byte, with one peer call per chunk (`ceil(len / chunk)`), and copies none again on a second run.
- AC-3: a ranged GET through `PeerBlobStore` delivers exactly the asked bytes when one held extent covers them; the length a peer reports is the end of that extent, not of the blob; a range that starts past the held extent, or that one extent holds only in part, is `NotFound` so the caller goes elsewhere; a range of no bytes is `InvalidArgument` and sends nothing; a missing key is `NotFound`; HEAD reports the extent end or none.
- AC-4: the handler answers not found, without reading the local store, for any byte no held extent covers: a key with no extent, a start before or past every extent of the key, even when a local file holds those bytes. The held extents are the allowlist.
- AC-5: an answer the transport pool cannot hold is refused with `TOO_MANY_REQUESTS`; the reservation is released when the handler returns; a malformed request is `BAD_REQUEST`.
- AC-6: a peer whose answers are inconsistent (a length that changes between chunks, past-end after earlier chunks, fewer or more bytes than asked, bytes found past the end) fails the GET with a protocol error, and the copier leaves no local object. A missing reply is `Unavailable` and a garbled one a protocol error.
- AC-7: every write, delete, listing and register call on `PeerBlobStore` answers `Denied` and makes no peer call.

## Test plan

- AC-1: unit tests in `crates/transport/src/actions/blob.rs`.
- AC-2 to AC-7: `crates/node/src/peer_blob/tests.rs`, with an in-process peer that calls the handler directly, and a faulty peer for AC-6.

## S3 request budget

None: peer reads are transport calls. A copy from a peer replaces the source GETs a copy from S3 would make.

## Switch

None in this piece: nothing registers the handler or builds the store. The node wiring lands behind `serverless.store.local_copy.enabled` (default off).

## Risks

- **A peer's corrupt copy.** The copier checks the length; a checksum on `Blob` comes with the holdings records that name which peer holds what. Until then a peer copy is only used in the hybrid mode, where S3 stays the durable copy.
- **Serving load on the peer.** Each answer is at most 1 MiB and reserved from the transport pool while it is built; the pool, then the server's workers, bound concurrent answers. The transport pool is shared with inbound frames, so the node wiring sizes the copy rate against it. The copier's `RatePace` bounds the asking side.
