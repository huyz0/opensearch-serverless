# Metadata on the state store

## Serves

ADR 0908 (on `feature/ebs-mode`, [link](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/adr/0908-ebs-metadata-and-membership-without-the-object-store.md)), slice G1: the metadata callers go through the `StateStore` seam ([state-store](../state-store/SPEC.md)), so an EBS cluster can later keep them on the `state` role. On the bucket, which stays the default and the only backend on main, nothing changes: the same requests in the same order.

## Change

- `StateStore::put` and `StateStore::remove`: the object-store shaped writes the catalog makes outside a register protocol (a tombstone marker found by listing, an unconditional delete of a name). A value written by `put` is only listed and removed, never read. The defaults (`state::shaped`) create-or-swap and delete-from-the-generation-read, reusing a generation a conflict names, at most 8 attempts each, then `BlobError::Protocol`. `BlobState` overrides them with its store's own PUT and DELETE and says so (`shaped_writes_are_native`), so on the bucket each is still one request. `MeteredState` counts one swap or one delete over a native backend, and each register step over any other.
- `StateStore::generation`: the generation alone, for the defaults. The default reads the value into 4 KiB, and into the backend's largest value only when it does not fit; a backend that can tell the generation alone overrides it.
- `DescriptorStore` keeps its object store (an index's data, the key rules a layout must meet) and reaches every register through a `state`: names, descriptors, aliases, tombstones, tombstone markers, the sweep's listing and claims, name listings. `with_state` sets it; `new` keeps the object store's own registers. Its change stripes always follow its `state` (`with_state` and `record_changes_in`, in either order), so the two cannot split. Commit manifests read through it (`commit_segments`, `commit_bytes`) go through it too (third slice).
- `ChangeStripes` and `ClusterConfig` the same, with `with_state`. `ClusterConfig` still announces a change for its object store.

- Second slice: `ShardHeadStore` and `HeadRegisters` (`oss-cluster`), the takeover's `HeadWriters`, `BucketStore` (bucket manifests and open stripes) and the publisher's `OwnRegister` (a shard's commit register) the same way: `with_state`, and `OwnRegister::in_state` for `ShardPublisher::commit_register`.

- Third slice, commit manifests read or created outside the publisher: `PointInTimeStore`, `SnapshotTaker` and `SnapshotRestorer` (`oss-meta`, which `stock_restore` uses) get `with_state`; `commit_segments` and `commit_bytes` read through the descriptor store's registers (`DescriptorStore::registers`); the writer's takeover `restore` and `commit_checkpoint` take the register store as an argument, the node's opener (open, restore and standby prepare) passing its descriptor store's; the janitor's `Collector::with_registers` and `Checkpoint::with_registers` (the checkpoint slot itself stays in the object store). The node's dead-log collector passes the object store's registers until G2a.

- Fourth slice, the readers and removers whose split would delete or leak: the pack GC's `CommitReferences` gets `with_state` (descriptors, bucket manifests and commits read there, one read through a buffer kept for the source); index delete's shard purge and the janitor's orphan purge remove the commit register from the catalog's register store before the blobs when it is not the object store's own (`DescriptorStore::registers_elsewhere`): while blobs are left the orphan sweep still lists the container and finishes it, so a failure between the two leaks nothing. Reading through the register protocol, the pack GC now takes an empty object as an absent register, as every other register reader does (no writer makes one), and its reads enter the store's bounded register-version cache.

- Fifth slice, the remaining readers: the reader reads descriptors, commits, bucket manifests and shard heads (shard opens, read-ahead, unpublished and frozen opens, search pruning's commit reads) from the register store its `PooledStore` names (`PooledStore::with_registers`), handing each back laid out as on the object store (generation, then value) and exactly its length: a first read through a 64 KiB scratch buffer, one more through the reader's bound for a larger value, a key the store refuses its own error; the node's ISM counts and split head check read through their descriptor store's registers; a split restores its source from the register store `build_with_format` is given (the node's mover passes its descriptor store's).

- Sixth slice, the node's wiring: `oss_node::meta_registers::MetaRegisters` names where the deployment's registers are (the object store's own by default, or one `Arc<dyn StateStore>`), and builds every store over them: the catalog, change stripes, cluster configuration, points in time, snapshot taker and restorer, shard heads (both forms), the takeover's head writers, bucket manifests, the pack GC's commit references, a shard's publisher and the reader's `PooledStore`. It calls `with_state` (or `with_registers`, `in_state`) only for a store held elsewhere, so the default builds exactly what `new` built. The node's assembly `Config` carries it (`registers`), boot builds one and hands it to the assembly and to every pass it starts (tombstone, orphan sweep, pack collection, tail overlay, takeover, monitors, ISM counts); bucket wiring, the dead-log collector, snapshot take and restore take it too. `scripts/check-register-wiring.py` refuses the defaulting constructors (and `BlobState::new`) in the node's shipping code outside `meta_registers.rs`. Boot still builds the default value: the backend setting that picks another comes with the state role (G2a, `feature/ebs-mode`), with a boot-level test of the passes boot starts (tombstone, orphan sweep, pack collection, tail overlay, takeover, dead logs, monitors); AC-20 covers the assembly. `Publishing` and `JanitorPass` take the value in their constructors. A node holding its registers elsewhere does not arm splits until a split's halves publish there.
- Seventh slice, a home a family: `MetaRegisters` keeps three homes, the catalog's (descriptors and names, change stripes, points in time), the cluster configuration's and the shards' (heads, head writers, commit registers read by the publisher, the reader, the pack GC and snapshot take and restore, bucket manifests). `held_in` moves all three; `catalog_in` moves the catalog only, which is what `serverless.state.metadata.backend: group` uses until shard heads and commit registers follow (ADR 0908 G2c, after the publish p99 is measured). The cluster configuration stays in the object store with `catalog_in` because the node reads it before it can reach any other store. `MetaRegisters::of(&descriptors)` is gone: it gave a part the catalog's home for its shard registers, which with the catalog alone held would have put bucket manifests and commit reads in the group while the node's heads stayed in the bucket. A node holding only its catalog elsewhere still arms splits (its halves publish where the shards' registers are).

Not in these slices, and still reading, creating or deleting these keys on the object store, so **wiring a `with_state` or `in_state` alone is unsafe** until G2a builds every store from one backend value. The keys can be found by a tree check, which G2a adds with this list as its shrinking allowlist:
- the cluster configuration read before the node starts (`boot/persisted.rs`), which picks the node's settings and so cannot wait for a backend chosen by them: it reads the object store's register until a bootstrap value names another home;
- a split's halves, published with `ShardPublisher::new` (`oss-writer` `split`), so their commits land in the object store's registers while the source is restored from the register store given;
- a cross-cluster follower reading its leader's commit (`oss-replication` `remote.rs`): the leader's registers are the leader's deployment's, read over its bucket;
- a branch's view of its parent's commits (`oss-blob` `branch`, the node's `boot/branch.rs`): a branch inherits the parent bucket's registers;
- the orphan sweep finds a container by listing the object store, so it never sees a commit register held elsewhere whose blobs are all gone (both purges remove that register first);
- leases and the members index (G2b).

Also not in these slices: leases and the members index (`oss-cluster`, moved on `feature/ebs-mode` where that code has diverged, as G2b), node packs, the other admin families (templates, pipelines, security doc sets, PIT states, reclaim queue), which stay on the object store; the backend setting (G2a).

## Wiring (decided for G2a)

Three independent reviews of how a deployment's register store reaches every caller (2 for threading it explicitly, 1 for a process-wide table; the tie-break took the explicit form with a guard):
- The node's assembly builds one `Arc<dyn StateStore>` from the backend setting and hands it to every store through explicit-state constructors or `with_state`; there is no process-wide lookup. A table keyed by store was refused by all three: the reader's `PooledStore<S>` and the node's wrappers (`Shared`, `UsageStore`) are different values over the same bucket, so a lookup would miss them silently.
- `new(blob)` stays for tests and for the object-store default. A tree check refuses the defaulting constructors and `BlobState::new` in shipping code outside the node's wiring, with a planted violation in `scripts/selftest-checks.py`.
- A node test with the registers on `MemState` fails on any object-store request under a register prefix, and a formation marker refuses a node started on the other backend.

## Acceptance criteria

- AC-1: On `MemState`, `put` creates an absent register and replaces a present one, including one over 4 KiB, and `remove` deletes any generation and succeeds on none; a register that moves under every attempt ends in `BlobError::Protocol` after 8 reads; a conflict naming a generation is swapped from with no read in between; a failed read is the caller's error.
- AC-2: On `BlobState` over the emulator, `put` is one PUT and `remove` one DELETE; through `MeteredState` over it, the same one PUT and one DELETE reach the bucket and the counts are one swap and one delete. Through `MeteredState` over `MemState` each step is counted: a put on an absent register a read and a create, on a present one a read and a swap, a remove a read and a delete.
- AC-3: A catalog script (create, update, stale update, alias, refused create, resolve, list page, names, delete, sweep, re-create, unconditional delete, cluster setting), with tombstone and with conditional deletes, gives the same answers with its registers on `MemState` as on the bucket, and with them on `MemState` makes no request to the object store. With tombstones the sweep removes one.
- AC-4: The same script makes exactly as many state operations on `MemState` as requests on the bucket, plus one generation read for each object-store shaped write: 3 with tombstones (the marker written, the sweep's marker removal, the unconditional delete), 1 with conditional deletes.
- AC-5: Every existing exact request count of `oss-meta`'s descriptor suite (emulator, S3 client, filesystem) is unchanged.
- AC-6: A heads script (two takes, a refusal while the owner lives, a release, a take-over at the next term, a read, reading, releasing and deleting an index's heads) gives the same answers with the heads on `MemState` as on the bucket, leaves no key under the heads' prefix in the bucket, and its state operations plus the bucket's lease requests equal the bucket run's requests.
- AC-7: With the commit register on `MemState`, two publishes advance its generation by one and put only the two segment blobs in the bucket, with no read; a takeover settles a head held in `MemState`, and bucket manifests and open stripes are created, read and swapped in `MemState`, with no request to the bucket. Seen red with `HeadRegisters::with_state` planted as a no-op (the heads script read 0 heads, not 2).
- AC-8: Every existing test of `oss-cluster` and `oss-writer` passes unchanged, exact request counts included.
- AC-9: With a shard's commit only in `MemState`, a point-in-time capture and a snapshot capture given that store read it (and refuse with nothing published on the object store's registers, which hold none), a descriptor store given it reads its segments and bytes (none and 0 on the object store), and a snapshot restore given it creates the restored commit there and none in the bucket, while the copied file lands in the bucket. Seen red with `SnapshotRestorer::with_state` planted as a no-op.
- AC-10: A takeover restore and a commit checkpoint read given the register store the publisher swapped find that commit; given the object store's registers they find none.
- AC-11: A GC sweep given a register store holding the commit keeps the file it names and deletes the unreferenced one on its second sweep; without it the sweep reports no commit and lists nothing. A checkpoint slot given it captures the commit, and refuses on the object store's registers.
- AC-12: Every existing test of `oss-meta`, `oss-writer`, `oss-janitor`, the node's dead-log collector and the node's writer modules passes unchanged.
- AC-13: With the descriptor and the commit only in `MemState`, the pack GC's source given that store says a pack the commit names is named, with no whole-object GET reaching the object store; over the object store's registers it says not named. Its existing request counts are unchanged.
- AC-14: With the catalog in `MemState`, an orphan sweep deletes the gone index's container and removes its commit register from `MemState`, and keeps a live index's; a dry run removes neither. Seen red with the removal planted to run only on a dry run.
- AC-15: Deleting an index whose catalog is in `MemState` removes its shards' blobs and their commit registers there. Seen red with `registers_elsewhere` planted false.
- AC-16: With the fixture's descriptor and commit only in `MemState` and the reader's store naming it, a shard opens (term 2, 5 documents) with two register reads and no whole-object GET, only segment ranges; a small register is one read, a larger one two, each answer exactly its length; a refused key and a failing register store are their own errors; a register over the first read is read whole and framed with its generation, the reader's bound counts the generation, and an absent one is not found. Seen red with the register store ignored.
- AC-17: A split given a register store holding its source's commit builds; over the object store's registers alone it finds nothing published.
- AC-18: The ISM count over a descriptor store in `MemState` reads the descriptor and the commit there, with no request to the object store.
- AC-19: A split's hold check reads the head from its descriptor store's register store: with the head only in `MemState` it holds once the catalog is there, and not over the object store's registers.
- AC-20: A node assembled with its registers in `MemState` takes a cluster setting, publishes a write, creates, reads and deletes an index and serves a search, and the object store saw no request of any kind naming a descriptor, tombstone marker, change stripe, shard head, bucket manifest or open stripe, the cluster configuration or the shard's commit register. Seen red with the publisher's, the reader's and the index delete's register store unwired. With registers held, the node arms and serves no index split (its halves still publish to the object store's registers).
- AC-21: The cluster configuration, change stripes, shard heads (both forms), head writers and bucket manifests `MetaRegisters` builds read and write the register store when one is held and the object store by default; the reader's pooled store names the held store; a bad base is refused. Points in time, the snapshot taker and restorer and the pack GC's commit references are built through the same one-line `apply`; their reads of a held store are AC-9 and AC-13.
- AC-22: `scripts/check-register-wiring.py` fails on a node source file building a register store with its defaulting constructor, on one after an indented test-only item, on a register store imported under another name, and on `MetaRegisters::default()` outside boot and the assembly defaults (each planted in `scripts/selftest-checks.py`), and passes on the wiring module and on test code.
- AC-23: A node assembled with only its catalog in `MemState` creates and deletes an index there and sends the object store no request naming a descriptor, tombstone marker or change stripe, while its cluster setting and its shard's commit register are in the object store and not in the register store; `MetaRegisters::catalog_in` builds the catalog and stripes over the register store and the cluster configuration, pooled reader, shard register store and bucket manifests over the object store. Seen red with `catalog_in` planted as `held_in`.

## Test plan

- AC-1, AC-2: `crates/blob/tests/state_shaped.rs`.
- AC-3, AC-4: `crates/meta/tests/descriptors/catalog_on_state.rs`; seen red with the stripes' `with_state` planted as a no-op (5 GETs and 5 PUTs reached the bucket), and with the per-kind expectation wrong before the sweep ran on a conditional store.
- AC-5: `cargo test -p oss-meta`.
- AC-6: `crates/cluster/tests/leases/heads_on_state.rs`.
- AC-7: `crates/writer/tests/it/registers_on_state.rs`.
- AC-8: `cargo test -p oss-cluster -p oss-writer`.
- AC-9: `crates/meta/tests/descriptors/registers_on_state.rs`.
- AC-10: `crates/writer/tests/it/registers_on_state.rs`.
- AC-11: `crates/janitor/tests/gc/registers.rs`.
- AC-12: `cargo test -p oss-meta -p oss-writer -p oss-janitor`, `cargo test -p oss-node --test dead_logs`, `cargo test -p oss-node --lib writer::`.
- AC-13: `crates/writer/tests/it/pack_commit_refs.rs`.
- AC-14: `crates/janitor/tests/orphans/registers.rs`.
- AC-15: `crates/meta/tests/descriptors/registers_on_state.rs`.
- AC-16: `crates/reader/tests/it/registers_held.rs`, `crates/reader/src/shard_files/tests.rs`.
- AC-17: `crates/writer/tests/it/split_build/limits.rs`.
- AC-18: `crates/node/src/ism_counts/tests.rs`.
- AC-19: `crates/node/src/writer/split/context.rs`.
- AC-20: `crates/node/tests/server/registers_held.rs`.
- AC-21: `crates/node/src/meta_registers_tests.rs`.
- AC-22: `scripts/selftest-checks.py`, `scripts/check-register-wiring.py`.
- AC-23: `crates/node/tests/server/registers_held.rs`, `crates/node/src/meta_registers_tests.rs`.

## S3 request budget

Unchanged: AC-2 and AC-5.

## Switch

None: on main boot builds `MetaRegisters::default()`, so the bucket is the only backend and every store is built as `new` built it. G2a adds the node setting (`serverless.state.metadata.backend`, default `blob`) on `feature/ebs-mode`.

## Risks

- A store built with `new` and another with `with_state` in one deployment would split the catalog, and code outside `oss-meta` that reads catalog keys straight from the object store (for example the node's alias search, the reader's frozen indices, shard heads, pack commit refs) would see none. Mitigation in G1d and G2a, before any caller of `with_state` exists: G1d moves every reader listed above; one node setting picks the backend for every store, a tree check confines `with_state(` and `in_state(` to the node's wiring and refuses `shard_head_key`, `manifest_key`, `bucket_manifest_key` and `descriptor_key` feeding an object-store call outside a shrinking allowlist, an audit moves every direct catalog-key read, and a formation marker refuses a node on another backend.
- A marker written by `put` on the bucket is a plain object, on a register backend a register: only listed and removed, never read, so both work.
