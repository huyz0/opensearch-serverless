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

## Change, slice 3 (writer, copies, takeover)

- `stock::data_plane::ebs::Ebs`, wired into `Writers::over` on a member whose `Signed` runs: the copy gates (`boot::push_wiring::wire_copy_gates`, mode off as on a serverless node with no gate setting, so only on-disk shards are gated, always enforced); the quorum log committer and the takeover's quorum reader (`boot::copy_confirm::quorum_writer::install`, the predecessors taken before the takeover moves into the opener, peers called over the member's transport client signed by `Signed`, every serverless setting at its default); the released look (`released::wire`); peer reads of the local copies (`peer_reads::install_on`, answers on `Signed`'s own budget); the GC thread (`gc_tick`); and the holder: the holdings record claimed at start (one register write), reconciled off the start with what the local copies hold, then the writer's own copies kept through it and confirmations answered. The replica's upkeep runs the committer's upkeep too.
- `Searcher` reads through local copies (`assemble_reader_store::local_copies`) on a member that keeps them.
- `Signed` also answers copy confirmations and peer blob reads (late handlers, refused as starting until the holder and the copies are ready), on lanes as a serverless node's, each held to the member's bounds (4 workers, 8 waiting).
- Every member's lease renewal looks at its local-copy disk mark (one file read, no request): a member whose disk is lost names no `search` role, so no writer picks it as a holder.
- An `ebs` copy opens on a member that runs all this, refused only when the cluster's awareness names a zone attribute other than `zone` (E4); a member without it refuses as before. The zones members span are not checked at an open.
- `oss_cluster::heads::ShardHeadStore`: an unnamed take (an `ebs` open) now declines a head whose owner's lease somebody revoked, as the named take already took it, so the named take replays the owner's log at once. Before, an unnamed take refused such a head until the owner's claim in the head ran out (a lease lifetime): a stock promotion, which revokes a departed writer's lease first, failed until then. Cost: one lease read, remembered for a second, only when another owner holds the head.
- The QuorumForce closer is not run: it serves an admin route, and a member serves none.

Cost per member serving `ebs`: the holdings record's reconcile at start (one read a chunk, a write a chunk changed), the GC as on a serverless node (`serverless.ebs.gc` defaults), the released look (a descriptor and commit register read a released shard with waiting runs), the copy gate's confirmations and the quorum log's appends as on a serverless node. None scales with idle indices.

Two code reviews (both "merge after fixes", both judging the head-store change safe: it reaches only a state the named take already reached once the claim lapsed) led to: a member's readiness marks the copy disk only (no page-cache warming or reader ramp, which nothing on a member ends); peer reads answer from a 128 MiB budget of their own, apart from the replica's; a holdings reconcile that finishes after the writers stop fills nothing, and one that finds another process owning the record logs an error; the test waits for the holder before opening, checks the awareness refusal at an open, and checks that the cut-off writer, still running, acknowledges nothing after the promotion.

Gaps beyond E6's: a member stops its transport before its data plane, so closing an ebs primary at stop cannot have holders read its last commit: the close waits out the gate's deadline (10 s a shard) and the shard stays held, so the successor replays its log (no write lost, a slower stop; slice 4 measures it on the rig); the member's lease reports no disk class and no degraded epoch (a serverless node sets them on its settings tick, which a member has none of), so writers may pick a holder whose disk is filling; a member whose holdings record another process owns confirms nothing until it restarts; a promoted member does not re-ask holders when the kept copies are below the rule (the next publish gates again); an open arriving before the holdings record is reconciled is refused as not ready (one allocation retry spent), which the rig measures; after a writer's zone is lost a member writes on only while two live members share one other zone (a degraded epoch keeps both peers there), so three members in three zones stop writing until the lost zone's member is back.

## Change, slice 4 (the rig)

- `rig_ebs.py` beside this spec runs the milestone's acceptance on the stock rig: three Java nodes and five members over one fs store, in zones az1, az2, az2, az3, az3 (a degraded epoch keeps both peers in one other zone, so whichever member is promoted after a zone's loss writes on). An `ebs` index created through a Java node, written and counted through Java, its writer killed after writes it acknowledged and never published, the killed member started again on its disk and name, then a holder killed.
- A member reads the fleet once at its bucket's open, as a serverless node's start does. The rig found a member killed and started again, then promoted under a second, counting no holder but itself for a whole refresh period (20 s): every write refused, and Java moving the primary on. Cost: one fleet read at a member's start (the members index, the digest, the leases it does not hold), and the digest written there by the member that writes it, one period early.
- `rig_lifecycle.py` (docs/specs/stock-shard-lifecycle) now checks that an `ebs` index on its one remaining member acknowledges no write: the member opens `ebs` since slice 3, and a single member has no peers for the quorum log.

Gaps the rig found, owed by the next slice: a member's graceful stop (SIGTERM) of an `ebs` primary leaves the next primary unable to open (`cannot keep its commit from the nodes holding it: NoPeerCopy`), the head then held by the failed opener so others are refused (`is owned by node`); members started together refuse writes for up to a refresh period after the index goes green, since each read the fleet before the others enrolled (a serverless node announces itself to its peers at start; a member does not).

## Acceptance criteria

- AC-1: the first stock member records `blob+stock`; a later member starts with one more GET than before and no write of the record; a serverless node is refused on that bucket and a member on a serverless one, each naming `serverless.node.coordination`. A member's open writes the lease, the members index and the record, nothing else.
- AC-2: a member serving `ebs` with a copy directory reads the quorum replica and writer, copy confirmations and peer reads on, and its announced zone; without a directory it is refused naming `serverless.node.local_copy_dir`; a `hybrid`-only member with a directory is refused naming `ebs`; a stock `node.attr.zone` that differs is refused, one that agrees is taken, and a `hybrid` member announcing none keeps stock's.
- AC-3: that member's lease names role `search`, its zone, `THIS_BUILD` caps and the quorum writer; a `hybrid` member's names no role and no quorum writer.
- AC-4: a member's lease tick reads a lease another member wrote after it enrolled once the refresh period is up, and asks the store nothing on a tick within the period.
- AC-6: a writer signing with the bucket's secret reaches a member's replica over the member's stock transport server, addressed by `node.name` and the stock ephemeral id; one signing with another secret, and one signing nothing as a Java node does, are refused as forbidden; the replica's lane is 4 workers and 8 waiting, and the peer reads' and confirmations' lanes (slice 3) are as on a serverless node, held to the same bounds; a member without the quorum log adds no action and no lane.
- AC-7: each renewal of the member's lease reports the replica open (`quorum: true`) and stops once it leaves.
- AC-8: a member started with `ebs` and a copy directory answers a signed writer on its transport; stopped and started again in the same process, it reopens the journal (same incarnation).
- AC-9: on members in three zones (a second in the third), an `ebs` primary acknowledges a write on the quorum log; a refresh publishes once the writer's own copy and a holder in another zone keep the commit; the bucket holds no segment file and no write log of the shard, only registers; with the writer cut off unclosed, a member promoted under a state that no longer lists it takes the head at once, reads the published write and the write acknowledged after the publish, and writes on, degraded, while the cut-off writer acknowledges nothing more; an awareness naming `rack` refuses the open.
- AC-10: a member running the quorum log refuses an `ebs` copy only when the cluster's awareness names a zone attribute other than `zone`.
- AC-11: a member whose local-copy disk is lost names no `search` role at its next renewal.
- AC-12: an unnamed take declines a head whose owner's lease was revoked, writing nothing, and the named take then takes it naming the owner.
- AC-13: a member opening a bucket another member enrolled in knows that member's lease at once.
- AC-14: `rig_ebs.py` passes against a rig of three Java nodes: an `ebs` index on five members goes green, every write acknowledged through a Java node is found by get and counted through a Java node after the writer's kill, the killed member's restart and a holder's kill, the promoted member takes writes; run with the slice 2 build, it fails (the index never goes green).
- AC-5: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` is clean.

Slice 4 adds the rig run's criteria here.
