# Shard copy seam and local-first reads

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 2a: the `ShardCopier` plug and a store that serves copied segment blobs from local disk. Slice 2b adds the peer copier over the transport and wires the hybrid mode into the node.

**Changed by [extent-copy](../extent-copy/SPEC.md):** the unit of copy is now an extent of a blob, stored under a derived local key, and `LocalFirst` serves ranges inside held extents instead of keys under prefixes.

## Change

- `oss_blob::copy::ShardCopier`: makes a list of immutable blobs present in a local store. It skips blobs already there with the right length, streams each through the caller's buffer, writes it with a conditional create so a crash never leaves a partial blob under its key, and reports bytes and blobs copied.
- `oss_blob::copy::RelayCopier`: a `ShardCopier` that reads from any `BlobStore`, such as S3 or a peer's read-only store. It is paced by an injected `Pace` that bounds bytes per second.
- `oss_blob::copy::LocalFirst`: a `BlobStore` over a local store and a remote one. A GET of a key under a copied prefix is served locally when the local copy exists, and from the remote otherwise, or when the local read fails before handing the caller any byte. HEAD stays on the remote, so an existence check never answers from a cache. A delete of a copied key removes the local copy after the remote one. Everything else goes to the remote only: writes, conditional creates, HEAD, registers and listings. An empty copied prefix is refused. **In the hybrid mode the remote (S3) stays the durable copy**, and local blobs are a cache (ADR 0900 section 5).

What does not change: no role uses these yet, no blob format changes, no setting is added.

## Acceptance criteria

- AC-1: after `RelayCopier::copy` of N blobs, the local store holds each with the same bytes, and the report counts N blobs and their bytes. Copying the same list again copies 0 blobs and makes no GET of the source.
- AC-2: a blob already local with a different length is replaced: it is deleted, then copied.
- AC-3: a source error in the middle of a blob leaves no object under its key locally (the conditional create never ran), and the copy returns the error. A later copy completes it.
- AC-4: through `LocalFirst`, a GET of a copied key makes 0 requests on the remote meter, and the same bytes as the remote. A GET of a key that is not copied makes exactly the remote's requests. A ranged GET is served locally too. A local read that fails before handing the caller a byte (a range past the end of a truncated copy included) is served from the remote.
- AC-5: through `LocalFirst`, `put`, `create_if_absent`, `head`, a `delete_many` of keys outside the copied prefixes, the register operations and the listings reach only the remote, and the local store sees no request. A `delete` or `delete_many` of a copied key deletes it remotely and then locally, and a GET afterwards answers not found.
- AC-6: with a `Pace` of R bytes per second through an injected clock, copying B bytes waits at least `B / R - one chunk` seconds in total, and never sends a chunk early. Idle time earns at most one second of credit.
- AC-7: copy memory is the caller's buffer only: the copier allocates nothing per byte, checked by the crate's peak-memory harness over a 64 MiB copy with a 1 MiB buffer.

## Test plan

- AC-1 to AC-3, AC-6: `crates/blob/tests/it/shard_copy.rs` over the emulator as the source and `FsStore` as the local store, with the failure paths (a fault-injecting source, a lost race, an overlong body) in `crates/blob/tests/it/shard_copy_faults.rs`.
- AC-4, AC-5: the same file, counting requests on both meters.
- AC-7: its own test binary, because the counting allocator is process-wide.

## S3 request budget

The copy costs one HEAD on the local store per blob, one local PUT per blob copied and one local DELETE per blob held with the wrong length, and on the source one GET per blob not already local. A delete of a copied key through `LocalFirst` adds one local DELETE; a GET of a copied prefix that misses locally adds one local GET before the remote one. Those are the GETs a reader would have made on first read anyway. A copied blob then costs no further remote GET for the life of the copy. There is no LIST and no PUT on the source.

## Switch

None in this slice: nothing calls it. The node wiring in slice 2b lands behind `serverless.store.local_copy.enabled` (default off) and a bootstrap path for the local store.

## Risks

- **A local copy that is stale.** Segment blobs are immutable and their keys are never reused (ADR 0007, blob keys carry a UUID), so a local blob under a key is the remote blob. The copier's length check replaces a truncated file, and `LocalFirst` falls back to the remote when a range runs past a short copy. A full GET of a corrupted copy of the right length is not caught: checksums on `Blob` come with the peer copier, which is why `Blob` is non-exhaustive.
- **Disk use.** Only deletes through `LocalFirst` remove local copies; a blob the remote GC deletes elsewhere stays until the per-node GC slice reclaims it.
- **A long GET held open while paced.** The source GET stays open while the pace sleeps; at low rates a server may close it, and the copy restarts the blob. Ranged resume is for the peer copier.
- **Disk full.** The copy surfaces the local store's error, and `LocalFirst` falls back to the remote for anything not copied.
