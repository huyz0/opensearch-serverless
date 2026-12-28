# Extent copies

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md): the unit a node copies to local disk. It changes [shard-copy](../shard-copy/SPEC.md) and [peer-blob-copy](../peer-blob-copy/SPEC.md) where they differ: those copied whole blobs under their own keys.

## Decision

A commit's files sit in three forms: a blob per file, a range of a per-shard segment blob, or a range of a node pack that also holds other shards' segments. Node packs are on by default and take every segment blob up to 8 MiB, so most of a small shard's bytes, and every fresh segment, are packed. The unit of copy is therefore the **extent**: one contiguous run of a shard's bytes in one blob, found by merging the commit's file ranges by key. A copy of an extent costs one ranged GET, needs no blob length (so no HEAD), and copies no other shard's bytes.

Decided by two independent reviews and a tie-break (2026-12-07). One review chose whole per-shard blobs with packed files left to the page cache; the tie-break found packed bytes are most of a small shard and the hottest data, and chose extents. EBS-mode pack policy (packs off, or a range per packed segment) stays with the EBS ADR.

## Change

- `oss_blob::copy::plan`: merges `(key, offset, len)` file ranges into extents; ranges of one key that touch or overlap join, empty ones drop, gap bytes are never included.
- `oss_blob::copy::local_key`: an extent is stored locally under `<key>#<offset>:<len>`. Remote keys are never reused, so the bytes under a local key never change.
- `Blob` gains an offset (`Blob::extent`); `RelayCopier` copies each extent with one ranged GET into its local key, and records it in an `Extents` index when given one.
- `oss_blob::copy::Extents`: the held extents by remote key, bounded in entries.
- `LocalFirst` serves a ranged GET that falls inside a held extent from the local copy at the shifted offset. A whole GET, a range crossing an extent's edge, a range in a gap, and an unheld key go to the remote without touching the local store. A delete removes every local extent of the key. A local copy of the wrong length is never served as the extent.
- `BlobReadHandler` serves a peer only from held extents: a read whose first byte no held extent holds answers not found; one running past the extent's end stops there, and the answer's object length is the extent's end.

## Acceptance criteria

- AC-1: `plan` over overlapping, touching, empty and multi-key ranges gives sorted, non-overlapping extents whose bytes are the union of the ranges and nothing more.
- AC-2: copying a shard's runs of a pack shared with other shards writes exactly the sum of its extents, with one ranged GET per extent, no HEAD and no LIST.
- AC-3: a range inside an extent is served with 0 remote requests and the same bytes, at any offset in the extent; a range crossing an edge, in a gap, a whole GET, or of an unheld key makes exactly the remote's requests and no local request.
- AC-4: a local extent of the wrong length is found before a byte is served (a local HEAD, no S3 request), deleted and forgotten, and the remote answers.
- AC-5: a delete of a key removes all its local extents and empties them from the index.
- AC-6: the index refuses entries past its bound and changes nothing; dropping and retaining free entries.
- AC-7: a peer holding only one extent of a pack serves a copy of exactly that extent; any byte outside its held extents, a key it holds no extent of, and a local key asked by name answer not found without a local read.

## Test plan

- AC-1, AC-6: unit tests in `crates/blob/src/copy/extent.rs`.
- AC-2 to AC-5: `crates/blob/tests/it/shard_copy.rs` and `crates/blob/tests/it/shard_copy_extents.rs`.
- AC-7: `crates/node/src/peer_blob/tests.rs`.

## S3 request budget

One ranged GET per extent not yet local; no HEAD, no LIST. A commit's extents number at most its segments plus its unpacked whole-file blobs.

## Switch

None yet: nothing in the node builds these. The node wiring follows behind a default-off setting, with restart (rebuilding the index from the current manifests) and cleanup of extents no current commit names.

## Risks

- **Double disk use with the page cache disk tier.** Bytes served from a local extent may also be kept by the page cache's disk tier; the node wiring must skip one or share one budget.
- **Prefetch joins cross extent edges.** The reader's prefetch planner joins ranges up to 32 KiB apart, so a joined range can start in one extent and end in a gap or another extent; `LocalFirst` then serves it from the remote. The node wiring must plan prefetch with a gap of 0 when local copies are on, or split joined ranges at extent edges.
- **Integrity.** A local extent of the right length is not checksummed until `Blob` carries a checksum.
