# TLA+ models of metadata management

Two models of how the cluster keeps index metadata, in S3 mode (descriptors, shard heads and commit registers as registers in the bucket) and in local-nodes mode (the same registers on the state group, [ADR 0908](../../adr/0908-ebs-metadata-and-membership-without-the-object-store.md) G2a, G2b and G2c, with an `ebs` index's segments on node disks). They look for cases the code or the G2c design misses. The quorum write log has its own model in [../quorum-log](../quorum-log/README.md), and the state role's Raft has its own simulation (ADR 0902), so neither is modelled again here: a register is a linearizable key with create, compare-and-swap and delete, on either store.

## Formation.tla: where each family lives

Models `crates/node/src/boot/formation.rs` and `ClusterConfig::set_once_each`: the reserved keys in the bucket's cluster config register that record where the catalog (G2a), the leases (G2b) and the shards (G2c, as designed) live, and the boot check that refuses a node set otherwise.

- Nodes are set to `blob` or `group` for each family (members on the group need the catalog there, shards on the group need the members there) and run a binary of version 1 (main, no record), 2 (G2a: catalog record), 3 (G2b: catalog and members records) or 4 (G2c as designed: all three). A binary keeps a family it has no switch for on the bucket.
- A boot reads the register, makes the bucket checks once (a version-2 node LISTs one descriptor key, a version-3 node HEADs the members index, a version-4 node LISTs one key under `shards/`, a head, as `bucket_shards` does; each only for a family it would put on the group with no record), then CASes the missing keys from its read. A lost CAS reads again and retries **without** checking the bucket again, as the code does. Then it compares and runs or refuses.
- A running node enrols (members data where it keeps leases), creates indices, takes heads (only of an index the catalog holds) and publishes. `PUT _cluster/settings` moves the generation and keeps the records. Nodes stop, and an operator may change a stopped node's settings or binary.

Properties: `OneHome` (two running nodes never keep one family in two stores: each would take heads or leases in its own, and no CAS separates them), `NoStranded` (a node keeping a family on the group never leaves that family's data in the bucket: an old head names writers whose logs a successor replays, an old lease names epochs), `RecordStable` (a record never changes once written).

Rules (`Rule`): `code` as built; `absent_is_blob`, where a key missing from a register that already holds an earlier record reads as `blob`; `fold`, which adds that a family recorded on the group changes the value of a key every older binary already compares (the catalog's), so an older binary refuses. `HeadsInCheck` is TRUE for G2c's check as built (a head) and FALSE for the check as the ADR 0908 G2c amendment words it (a commit register). `StopTheWorld` lets a node boot only while every running node has its binary; `OldBootsLate = FALSE` keeps an older binary from booting after a newer one wrote a record it does not know.

## IndexLifecycle.tla: create, delete, reclaim, sweep

Models one index name with two incarnations (`u1`, then `u2`), one shard, and everything that changes or removes its metadata: `IndexLifecycle::create_index`, `delete_index_with` and `reclaim_inner` (`crates/meta/src/lifecycle`), `shards::purge`, the orphan sweep (`crates/janitor/src/orphans`), `ShardHeadStore::acquire` (`crates/cluster/src/heads/store.rs`), the writer's publish (`crates/writer/src/publish`), point-in-time capture (`crates/meta/src/pit/capture.rs`) and, in local-nodes mode, each holder's own GC (`crates/node/src/node_gc.rs`).

- **Mode `s3`:** descriptor, head and commit register in the bucket; segment blobs in the shard's container, beside its commit register, so the orphan sweep's listing sees both.
- **Mode `ebs`:** descriptor, head and commit register on the group; segment blobs on the writer's disk. The reclaim queue and the orphan sweep stay on the bucket, which holds no container of an `ebs` index. Purges remove a commit register held elsewhere first. A holder lets go of an incarnation's blobs once its descriptor is gone or names another uuid. Points in time refuse an `ebs` index (`OnNodeDisks`), so the model takes none.
- **Writers** serve the incarnation their cache names; a cache may be stale for any time (the change stripes refresh it later). A writer takes the head (keyed by the name, not the uuid: absent at term 1, unowned, expired or another incarnation's at the next term), writes blobs, publishes by swapping the commit register (fenced by a higher term; an absent register is created, since a writer cannot tell a purged register from one never written), and lets go: either it stops holding the shard with the head left naming it, or, with everything it wrote published, it gives the head back (`ShardHeadStore::release` clears the owner at its term, a new generation), so a delete after that finds no writer and purges at once.
- **The delete** reads the descriptor and its heads, files a reclaim intent, removes the descriptor at the generation read (a concurrent mapping change makes it lose), removes the heads it read if unchanged, and purges at once only when no shard had a writer. It may stop after any step.
- **The reclaim** takes an intent, does nothing and drops it when the index is live under that uuid, otherwise removes heads still naming the uuid and purges when a shard had a writer or a head reappeared. With `ReclaimLate = FALSE` it may take an intent at any time, so it can run before the delete that filed it removes the descriptor: a delete that stalls past the 120 s delay, or, on the group, a removal answered with an error whose Raft entry a later leader commits after the client gave up. With `ReclaimLate = TRUE` it takes an intent only once the delete that filed it has stopped, so the delay always holds. Each intent carries the delete that filed it, as two deletes' intents have different keys.
- **The orphan sweep** lists containers, reads the descriptor, reads the pins, and purges containers of an incarnation that is gone, the register last.
- **Points in time** (s3) write their marker, which pins the name, before reading the descriptor and the commit, check the incarnation again, and pin the incarnation they froze while live.

Bounds: two incarnations, one shard, one or two writers, terms up to 2, `MaxTakes` heads written in all (a swept head is taken again at term 1, and a head given back and taken again gets a new generation; most configs set 3, the local-nodes safety and leak runs 99), `MaxDeletes` delete requests, `MaxBlobs` blobs a writer, `MaxCatGen` descriptor changes.

Properties: `LiveNamed` (what the live incarnation's commit names exists), `PitNamed` (what a live point in time froze exists), and the liveness properties `RegistersCleaned`, `DataCleaned` and `HeadsCleaned` (once writers and points in time stop, a dead incarnation's commit register, blobs and heads are all eventually removed; checked with weak fairness on every cleaner and on writers letting go). `SweepOn` says whether the orphan sweep runs: `serverless.janitor.orphan_slice_budget` is 0 by default, which turns it off. `Fixes` adds proposed changes: `register_sweep` (the orphan sweep also walks commit registers the group holds) and `head_sweep` (it also removes a head naming an incarnation that is not the live one).

Planted faults (`Bug`): `reclaim_skips_check` (the reclaim purges without checking that the index is gone; `MC_bug-reclaim.cfg`), `purge_ignores_pins` (a purge skips the pin read; `MC_bug-pins.cfg`) and `pit_skips_verify` (a point in time skips its incarnation check; not caught, and need not be, see VERIFIED.md AC-5).

## Running it

```bash
# tla2tools.jar of the 1.8.0 pre-release (TLC2 2026.12.16, sha256 b6cd3c359d6b9f5ee8af6699fb8e0e87606cbbff644954fbe79fd8f4b68da6f7)
mkdir -p /tmp/tla
curl -sSL -o /tmp/tla/tla2tools.jar https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar
echo "b6cd3c359d6b9f5ee8af6699fb8e0e87606cbbff644954fbe79fd8f4b68da6f7  /tmp/tla/tla2tools.jar" | sha256sum -c
docs/model/metadata/check.sh formation-g2b-only     # every node on G2b: clean
docs/model/metadata/check.sh formation-g2b          # G2a and G2b binaries together: OneHome violated
docs/model/metadata/check.sh life1-ebs              # local-nodes mode, one writer, safety
docs/model/metadata/check.sh live-ebs-RegistersCleaned   # the leak found
```

`check.sh <model>` runs `MC_<model>.cfg`; its first line names the module and its second says what the model is. `TLC_WORKERS` and `TLC_HEAP` tune the run.

## Results

Every run with its figures, and the findings, is in [VERIFIED.md](../../specs/metadata-model/VERIFIED.md); the spec is [metadata-model](../../specs/metadata-model/SPEC.md).
