# `ebs` indices on stock members

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): an `ebs` index (writes acknowledged on the cross-zone quorum write log, segments on node disks with copies in at least two zones; [ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md)) lives on Rust members of a stock cluster, as `hybrid` indices already do ([stock-shard-lifecycle](../stock-shard-lifecycle/SPEC.md)). Until this spec, every `ebs` copy is failed at open: a member runs no quorum log and keeps no copies.

## Decisions

Decided by two independent reviews that agreed on every point:

- **E1.** A member that holds copies (serves `ebs`, has `serverless.node.local_copy_dir`) names the lease role `search`, since the copy gate, peer reads and repair pick holders by it; any other member names no role. Those are exactly the members Java places `ebs` copies on. A serverless node never shares a member's bucket: the formation record carries `+stock` (ADR 0218 section 3, principle 5), and each side refuses the other's.
- **E2.** No serverless cluster setting reaches a member, so a member serving `ebs` with a copy directory runs the switches a serverless node reads at start (`serverless.copies.holder.enabled`, `serverless.wal.node_log.quorum.replica.enabled`, `serverless.wal.node_log.quorum.enabled`); every other serverless cluster setting takes its default. No new setting. An on-disk shard's copy gate is enforced whatever the mode (`copy_gate::rule`), so `hybrid` shards on the same member keep no gate.
- **E3.** The quorum log, copy confirmation and peer blob read actions are signed as on a serverless node (`Guarded`, the bucket's transport secret), with the lease's identity: `node.name` and the stock ephemeral id.
- **E4.** A member's zone is the `zone` it announces in `serverless.node.attributes`; stock's `node.attr.zone` naming another is refused at start, on every member. A member announcing none keeps stock's, as before.
- **E5.** Every member with a bucket reads the fleet's leases each refresh period, as a serverless node does: an `ebs` shard's peers and holders are picked from them, and the lowest live member writes the lease digest the others read, so a `hybrid` member with the lowest id must take part or every `ebs` member reads every lease. Its lease reports the quorum writer before it is first written.
- **E6.** Run: replica, upkeep, closer, quorum writer and takeover reader, local copies, peer reads, copy gate, own keep, keep-taken, holder and holdings, GC, released runs. Not run yet (named gaps): repair (an idle shard whose holder is lost stays at one copy, so a second disk loss loses acknowledged writes), the dead-log pass (a node that never returns leaves its epochs and journal tails), drain, shed, scrub.
- An open never checks the zone shortfall: a copy promoted after a zone loss runs a degraded epoch. Create does.

## Change, slice 1 (lease, switches, record)

- `boot::formation`: `Homes.stock`; a stock member's record is `blob+stock`; a serverless node refuses a bucket so recorded and a member refuses one recorded without it, each naming `serverless.node.coordination`.
- `stock::data_plane::bucket`: the member settles the record at open (one more register GET each start, one write in the bucket's life); its lease names `search` when it holds copies, its zone, `THIS_BUILD` caps and the quorum writer; while the fence holds, it reads the fleet each refresh period (`Membership::refresh`: an index read and a digest a member a period, the lowest live member re-reading each lease once a third of a lifetime and writing the digest). These scale with members (at most 256), never with indices. This supersedes the hosting amendment's "no fleet refresh".
- `stock::config`: a member serving `ebs` must name a local copy directory (else Java would place `ebs` copies on a member that keeps none) and runs the switches of E2, forced on; local copies refused on a member that does not serve `ebs`; zone per E4.

Rollout: a member binary from before this spec never checks the record, so it can share a bucket a serverless node formed, and a serverless node started first on a bucket only such members used records `blob` and then locks newer members out. Start a newer member first.

Still refused in slice 1: every `ebs` copy at open (`data_plane::zones`).

## Change, slice 2 (signed actions, the replica)

- `stock::data_plane::signed::Signed`: on a member serving `ebs` (quorum log and copy directory), an `Authenticator` over the bucket's transport secret (`TransportSecretStore`, cached as on a serverless node) with the lease's identity (`node.name`, stock ephemeral id); the quorum log replica's five actions registered behind it (`boot::copy_confirm::quorum_log::register`, journal in `<local_copy_dir>/quorum-log`), on their own lane of the member's transport server, its upkeep thread once the bucket opens (forgets dead writers' epochs, over the bucket's registers; the member's own writer joins it in slice 3), and closed when the member stops (the closer starts right after the journal's opener, so a failed start still lets the journal go). Any other member adds nothing.
- The member's transport memory is shared with the shard actions and the manager's publications, so the replica's lane is at most 4 workers and 8 waiting (at most 12 runs of 16 MiB held there), and its answers reserve from a 256 MiB budget of their own.
- `stock::start` opens the object store once, before the transport binds, for the secret and the bucket.
- The bucket lease reports at each renewal whether the replica takes appends (`LoadReport::set_quorum`), so writers pick the member as a peer only while it does.

Cost: the transport secret is read as on a serverless node (cached for a lease lifetime; the first signed request in a bucket only members used creates it); the replica's upkeep reads the registers of writers whose epochs it holds, as on a serverless node.

Gap: the replica's disk counts are not shown in the member's stats (a member serves no serverless stats route).

## Acceptance criteria

- AC-1: the first stock member records `blob+stock`; a later member starts with one more GET than before and no write of the record; a serverless node is refused on that bucket and a member on a serverless one, each naming `serverless.node.coordination`. A member's open writes the lease, the members index and the record, nothing else.
- AC-2: a member serving `ebs` with a copy directory reads the quorum replica and writer, copy confirmations and peer reads on, and its announced zone; without a directory it is refused naming `serverless.node.local_copy_dir`; a `hybrid`-only member with a directory is refused naming `ebs`; a stock `node.attr.zone` that differs is refused, one that agrees is taken, and a `hybrid` member announcing none keeps stock's.
- AC-3: that member's lease names role `search`, its zone, `THIS_BUILD` caps and the quorum writer; a `hybrid` member's names no role and no quorum writer.
- AC-4: a member's lease tick reads a lease another member wrote after it enrolled once the refresh period is up, and asks the store nothing on a tick within the period.
- AC-6: a writer signing with the bucket's secret reaches a member's replica over the member's stock transport server, addressed by `node.name` and the stock ephemeral id; one signing with another secret, and one signing nothing as a Java node does, are refused as forbidden; the lane is 4 workers and 8 waiting; a member without the quorum log adds no action and no lane.
- AC-7: each renewal of the member's lease reports the replica open (`quorum: true`) and stops once it leaves.
- AC-8: a member started with `ebs` and a copy directory answers a signed writer on its transport; stopped and started again in the same process, it reopens the journal (same incarnation).
- AC-5: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` is clean.

Later slices add their criteria here: the writer, copies and takeover (slice 3), the lifted refusal and the rig run (slice 4).
