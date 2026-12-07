# Holdings records

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 1. Slice 3 is built in parts, each behind its own spec:

1. Holdings records: which shards a node holds a copy of (this spec).
2. Copy confirmations and publish-after-copies: the writer swaps a commit register only after the commit is on the minimum copy count in at least 2 zones; a holder records the shard here before it confirms.
3. Drain-then-confirm decommission with pins.
4. Repair of a lost node from its holdings record, by the rendezvous winner over live nodes for the dead node's id.
5. Peer-first copies (a holder named by holdings or placement serves the extents), disk weights in rendezvous, and copy stats in node stats.

## Change

- `oss_format::holdings`: the keys and bytes. A node's record is the owner register `{base}cluster/holdings/v2/{node}/owner`, holding the ephemeral id of the process that owns it, and `HOLDINGS_CHUNKS` (1024) chunk registers `{base}cluster/holdings/v2/{node}/{chunk}`, `0000` to `1023`. A chunk is a line `owner <ephemeral id>`, naming the process that wrote it last, then the shard names in byte order, one a line. `v2` names the layout (`v1` was never written), so a later chunk count is a new prefix, not a migration in place. A shard is a caller's opaque name (the index uuid and shard number in later parts); its chunk is the unsigned absolute value of the Java-compatible murmur3 `i32` hash of the name (`placement::murmur3`) modulo 1024, so every node finds it in the same chunk. An absent register is an empty chunk.
- `oss_cluster::holdings::Holdings`: one process's hold on its node's record. The record is keyed by node id alone, so it is found again after any restart, clean or not: nothing is orphaned and no LIST is needed.
- `Holdings::claim(state, base, node, ephemeral)` swaps the owner register to the process's ephemeral id (one read, one swap; none when it already names it). A process claims once at start, while it holds its node's lease with that ephemeral id; a later claim fences it. A claim that finds, on a reread after a conflict or an ambiguous error, an owner other than the one it first read and other than itself fails `Fenced`: it never takes the record back from a newer process.
- `apply(adds, removes)` groups its names by chunk and writes each chunk whose set changes once, by compare-and-swap from the generation last read or written; `add` and `remove` are batches of one. A name in both is added. The process keeps each chunk it has touched in memory as its exact bytes, so a steady process reads nothing. A conflict or an ambiguous error rereads that chunk and tries again, at most 8 times, with no backoff; a definite error (`CapacityExceeded`, `InvalidArgument`, `Denied`, `Unexpected`) returns at once.
- **Fencing.** A chunk written last by another process is rewritten under this process's name, its names kept, even when its set is unchanged, and a chunk is created, only while the owner register names this process (one read); otherwise the call fails `Fenced` and writes nothing. So a name a newer process recorded is never removed by an older one: the newer one's chunk carries a generation the older one only learns by rereading, and the reread shows the newer writer. An older process may still write a chunk the newer one has not touched yet; the newer one keeps those names when it adopts the chunk. A cached chunk answers a no-op without a request, so an older or cleared process can believe a shard is recorded when it is not: `owned()` (one read) says whether it still owns the record.
- After `apply` fails, the shard may or may not be recorded: a caller does not confirm a copy of it. The whole batch can be applied again.
- `Holdings::read(state, base, node, visit)`: visits every shard a record names, for the repair coordinator: 1024 register reads (one more for each chunk past 64 KiB) through one buffer, no LIST.
- `Holdings::clear(state, base, node, dead, repaired)`, for the repair of a node whose process `dead` was lost, returns `Cleared { deleted, kept, live }`. When the owner register names another process, the record is that process's, names it inherited included, and nothing is deleted (`live`). Otherwise the owner register is deleted first, at the generation read, so `dead`'s `owned()` turns false and it creates no chunk (a claim between the read and the delete makes the delete fail: `live`, nothing deleted). Then each chunk whose every shard `repaired` accepts is deleted at the generation read, whoever wrote it, so chunks an even older process wrote are cleared too and the record empties; a chunk a process rewrote meanwhile stays (`kept`). A record is done when a clear keeps nothing.
- Bounds: a shard name of 1 to 512 bytes with no control character; a node id as a lease's (1 to 128 bytes, no `/`, space or control character); an ephemeral id of 1 to 128 bytes with no space or control character; a chunk value at most the store's `max_value` (16 MiB on both backends), so a node holds at most about 1024 × `max_value` / (name + 1) shards, less with hash skew. Past it, the batch refuses with `Full` at that chunk and writes nothing more. Memory: the chunks touched, as their exact bytes, so at most the record's own size (about 41 B a shard of 40-byte names, about 27 MB at 670,000 shards).
- The Java nodes list `cluster/members/` by the `lease-` prefix only and never read `cluster/holdings/`.

Obligations on later parts, which this record alone cannot meet:

- Part 2 confirms a copy only after the `add` that records it returned `Ok`, and only while `owned()` is true and its lease is self-valid; `owned()` is a point-in-time read, so the confirmation itself carries the holder's ephemeral id and the writer counts it only while that id's lease is live.
- Part 2 records through `apply` in batches (group commit of concurrent adds), not one `add` a copy: one `add` a shard costs a swap of a whole chunk (about 27 KB at 670,000 shards a node), so a node filled shard by shard would write about 670,000 × 27 KB.
- Part 2 makes a restarted process reconcile its record with its disk: `Holdings::reconcile` (AC-9) of the shards its replayed pins hold, before its first confirmation (docs/specs/ebs-copy-confirm, 2d). A shard with any pin counts as held even when a file of its set is missing, so the record errs towards more repair. Cost, a process start in EBS mode: 1,024 chunk reads (a second read for a chunk past 64 KiB), plus for each chunk changed or naming a shard and last written by the previous process one owner read and one swap (up to 2,048 more on a node holding many shards); process starts are rare. It runs off the boot path, after the node holds and renews its lease, so its sequential latency (estimated tens of seconds on S3 for a full node, not measured) delays only the holder's first confirmation. The chunks stay cached for the process's life (about the record's size, up to tens of MB at hundreds of thousands of shards), not yet reserved from the memory budget, as before for touched chunks.
- Part 4 clears only after `dead`'s lease is revoked or expired, and its `repaired` accepts only shards back at their copy count without counting a copy on this node id.


What does not change: nothing calls it yet; no request is made by any existing path.

## Acceptance criteria

- AC-1: a claim is one read and one swap, and no swap when the register already names the process; `add` of a shard into an absent chunk reads the chunk and the owner once each and writes once; `add` again, or `remove` of a shard not held in a chunk this process wrote, makes no request; `remove` from an absent chunk is one read and no write.
- AC-2: `read` visits exactly the shards added and not removed, across chunks, with 1024 register reads and no LIST; a chunk past 64 KiB is read whole, at one read more for the first such chunk of a call (the buffer then stays at `max_value`).
- AC-3: `apply` writes each chunk it changes once, whatever the batch size, and a name in both lists is added.
- AC-4: a newer process's claim fences the older one (`owned()` false for the old, true for the new); clearing the older process then deletes nothing; the newer process's first change to a chunk the older one wrote keeps its names, and even a no-op change rewrites such a chunk; the older process's later add or remove in a chunk the newer one wrote fails `Fenced` and writes nothing; when the newer process dies, clearing it deletes every chunk, whoever wrote it. A claim that finds a newer owner on its reread fails `Fenced` and the newer claim stands. A stale cached chunk of the owning process conflicts, rereads and keeps the other write. A cleared process's `owned()` is false and it creates no chunk.
- AC-5: an ambiguous write error ends with the change applied once: after a swap that applied with its answer lost (a claim, an add, a remove), a reread and no second swap; after one that did not apply (a claim, an add), one more swap.
- AC-6: a bad base, node id, ephemeral id or shard name is refused with `Refused` before any request; a chunk that would pass `max_value` fails `Full` and is not written; a definite store error (`CapacityExceeded`, an unexpected status) is returned after one swap; 8 conflicts end in `Store(Conflict)`; a read error is returned; a register that is not a chunk is `Corrupt`.
- AC-7: `clear` reads the owner and each chunk once (1025 reads) and deletes the owner register and each repaired chunk once; it keeps a chunk with a shard not repaired and one rewritten between its read and its delete, clears the rest on a later call, and reports `Cleared` exactly; a claim between its owner read and its delete keeps the owner register and every chunk.
- AC-9: `reconcile(held)` makes the record name exactly `held`: one read a chunk (no listing), an owner read before each chunk written that this process did not write, and one swap a chunk whose set differs or that names a shard and an earlier process wrote; a reconciled record makes no request on a second call, and the earlier process, still running, is fenced on the chunks it wrote; a chunk changed between its read and its write still ends naming every held shard (each chunk is written to its whole held set, not a delta); a chunk that does not decode, or whose held set does not fit, is skipped and counted and the rest reconciled; a bad held name is left out and counted; a process fenced before its first write changes nothing; a reconcile that fails midway runs again to the exact set.
- AC-8: a chunk is the murmur3 hash of the name modulo 1024, pinned by literal names and chunks; the keys and the chunk bytes are pinned by literals in `oss_format::holdings`' tests, with corrupt and truncated cases.

## Test plan

- AC-1 to AC-9: `crates/cluster/tests/holdings/main.rs`, `fencing.rs` and `reconcile.rs` over `MemState`, with a wrapper that counts reads, swaps, deletes and listings and can lose a swap's answer, fail a swap before it applies, answer every swap with a conflict or an error, fail reads, rewrite a register right after it is read (with its own value or another), and cap `max_value`. AC-8's bytes: `crates/format/src/holdings.rs` unit tests.

## Cost

State operations only, at placement rate: one swap per chunk a batch changes, none while a process's holdings do not change. At about 670,000 shards a node (10^8 shards, 2 copies, 300 nodes) a chunk is about 27 KB, so a swap writes about 27 KB. A process start: one read and one swap to claim; its first change to each chunk another process wrote, or to an absent chunk, costs one owner read more (at most 1024 a process life). A dead node: 1024 reads to repair, and 1025 reads plus one delete a chunk and one for the owner to clear, about 2,050 GETs (well under a cent on S3) at node-death rate. The object-store figures are inherited from `BlobState`; these tests run over `MemState` only. On the object-store backend a swap is one conditional PUT and a read one GET.

## Switch

None: nothing calls it until the EBS mode wiring, which is behind its own switch.

## Risks

- **2,048 reads per dead node** even for one holding few shards; fine at node-death rate. `read` could hand `clear` the generations it saw to halve it.
- **The record can name a shard the node no longer has** if it crashes between dropping a copy and the remove. Repair then copies a shard that may not need it; it never misses one, because a holder records before it confirms. A restarted process reconciles its record with its disk (part 2).
- **An older or cleared process's no-op answered from its cache**; closed only by part 2's obligations above.
- **A chunk past 64 KiB** costs a second read and a `max_value` buffer on each change that reads it; not reached at the sizes above (about 27 KB a chunk).
- **Conflicts retry with no backoff while the record's lock is held**, including `Throttled`; acceptable at placement rate.
- **One lock a record, held across store calls**, serialises a process's writes: a batch touching every chunk holds it for 1024 sequential swaps (tens of seconds). After an AZ loss a survivor gains about 335,000 shards; in batches that is a few full passes, one add at a time it would be hours. Part 2's group commit, or per-chunk locks, before EBS mode is used.
- **Deviation from ADR 0900 section 4's wording**: one record a node, owned by one process at a time, rather than a record a process; the ADR's "record stays until its shards are repaired" holds per chunk.
