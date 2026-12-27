# Settling the write-log epochs a member's earlier process left

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md). A Rust stock member writes through the S3 node write log under a bucket lease keyed by its `node.name` ([stock shard lifecycle](../stock-shard-lifecycle/SPEC.md)), so a restarted member takes up the epochs its last process left. The lease keeper names them ahead of the process's own in every lease and never deletes them ([node-log-trim](../node-log-trim/SPEC.md) AC-5), and nothing else ever drops them. The dead-log pass judges dead nodes only, and the own-log coverage covers the quorum log only. So each restart of a member that wrote adds its last epoch to the lease for good. A lease is at most 2,048 bytes and an epoch about 45, so after some 35 restarts the lease first loses its `ebs` fields, then can no longer be written: the member's writes are refused and its next enrolment fails.

## Decision

The options brief is `/mnt/project-files/stock-mode/m3-member-log-upkeep-options.md` in the project files; two independent reviews agreed on settling the inherited epochs on the member itself first (this spec), and the departed members' logs next with the same rule.

- **The member fences exactly the inherited epochs** (a conditional create in each, as a successor's fence) and judges every shard they hold records of.
- **A shard is published** when its commit register, read by key, records a local checkpoint at or past the log's highest sequence number for it; uuids are never reused, so this holds whatever the state says.
- **A head an earlier process of the member still holds waits**: the takeover that replays it comes first. Java places primaries; the pass never takes a head.
- **Otherwise only proof of deletion settles a shard:** its uuid gone from the applied state's metadata and tombstoned in its graveyard (`data_plane::deleted`). A missing index descriptor is never proof: the member's descriptors are a projection that can lag or leave an index out, and the janitor's rule (a missing descriptor reads as deleted) is not used.
- **The slots go first, the lease drops them after:** the slots of the settled epochs are deleted while the lease still names them, so the lease is the record of what is owed and a stop in between leaves them for the next judgment, which fences them again (the first free slot is now lower) and finds them settled again (commits never go back). Each epoch goes from the 1,024 slots above its fence (barrier fences, and blobs an earlier attempt's unordered batch left above a later fence), then down from the fence in batches of a thousand, so what stays is a prefix from the trim point, and the fence last, so a writer not as dead as it looked meets it as long as possible (`NodeLogStore::delete_settled`). Then the keeper stops naming them. Decided in `/mnt/project-files/stock-mode/m3-owed-deletes-options.md` (two reviews); a judgment after a stop may walk down through deleted slots, one GET each, bounded by what would otherwise have leaked.
- **Epoch numbers never go back:** a process numbers its first epoch above the highest its lease names and no lower than the clock in milliseconds at its start (`boot::support::next_epoch`, every node). Without the floor, a lease that forgot its epochs, or was pruned, would let the next process reuse a number whose slots below the recorded trim point, or a fence (a barrier up to 1,024 slots above the lowest one included), may remain; a leftover blob reads as a taken slot, so the writer is fenced, and a successor probing for the log's end can fence above it and miss the new writer's acknowledged slots below. A clash needs the new process's clock behind the earlier one's by more than the time since it started. The first version of this slice kept the highest epoch named instead; the clock floor replaced it (design brief m3-member-dead-log-options.md, two reviews).
- **Only while the member follows the manager:** a pass runs only while the fence holds and a state is applied.
- **Costs:** nothing is read while nothing is inherited, the steady state. A judgment fences each epoch once, and deleting a settled epoch takes at least four unbilled batch deletes (two for the slots above its fence, one a thousand slots below it, one for the fence); reads the headers of its unpublished range, and reads one commit register and one head per shard named. One that finds something still needed waits ten minutes, doubling to six hours. Requests scale with epochs and shards, not with time or indices.
- **A warning** is logged while the lease names 20 or more inherited epochs (about 60% of the 33 clock-numbered epochs that fit beside a member's fields), as settling can stall: a shard that never publishes, or a deleted index whose tombstone the graveyard (500 by default) already dropped.

## Departed members

A member that leaves for good (decommissioned, renamed) leaves its lease naming its epochs: the fleet read keeps that lease forever (a lease naming epochs is never pruned) and the log's blobs stay. Decided in `/mnt/project-files/stock-mode/m3-member-dead-log-options.md` ("Decision": two reviews, a tie-break on who collects).

- **Departed:** the fleet read the lease's renewal already makes found its lease run out or revoked with epochs named, and the applied state lists no node of its `node.name`. A member still listed is left to its own restart settle, so a member cut off from the bucket is not fenced out of writes.
- **One collector:** the lowest `node.name` among the nodes the applied state lists whose lease the fleet view holds live. A designee cut off from the bucket has no live lease and is passed over. Two members that briefly both think so are safe: the fence and the lease's forget are conditional writes.
- **The same rule:** the collector fences the epochs and judges each shard as above, a head the departed member holds (any process of it) waiting for its takeover.
- **Delete, then forget:** the slots are deleted as above while the lease names the epochs, then the lease forgets them by one swap, only while it names exactly those and is still not live, so a member back under the name keeps them named for its own restart settle (their slots were settled and are gone). A failed delete leaves the log named and judged again after the usual wait (ten minutes, doubling). A collected log is not judged again while the fleet view still shows the lease naming it.
- **A warning** is logged once a departed member's log has waited six hours.
- **Costs:** nothing is read while no member is departed. A judgment fences each epoch once and reads what the restart settle reads; one that keeps the log waits ten minutes, doubling to six hours, a departed member at a time. The pass runs on the restart settle's thread.

## Acceptance criteria

- AC-1: the lease keeper leaves a forgotten inherited epoch out of every later lease and counts the lease writes that land.
- AC-2: the judge settles a shard by a commit at or past the log, keeps it for a head an earlier process holds, and otherwise settles it only on proof of deletion; a missing descriptor keeps it.
- AC-3: a restarted member whose earlier process's writes are published deletes that epoch's slots from the trim point through the fence, then drops it from its lease; a failed delete leaves it named for the next judgment.
- AC-4: an unpublished write keeps the epoch, under a state that lists the index, one that only lacks it and one that tombstones it while the earlier process holds its head; once the new process takes the head, replays and publishes, the epoch is dropped.
- AC-5: a pass with the fence not holding or no applied state, or with nothing inherited, sends no request; a judgment that keeps the epochs is not repeated for ten minutes.
- AC-6: in the stock rig, a member restarted several times after writes names no earlier process's epoch once its shards publish, and after a restart with nothing inherited a write opens an epoch numbered above every one used.
- AC-8: a departed member's published log is forgotten by its lease and deleted by the lowest live member, unless a member is back under the name; a failed delete leaves the log named and judged again ten minutes later, and a collected log is not judged again; an unpublished one waits while the departed member holds the head, even for a tombstoned index, and with no head goes only once its index is tombstoned; a member the state still lists, a collector that is not the lowest live name, or no departed member reads nothing; a judgment that keeps the log is not repeated for ten minutes.
- AC-9: in the stock rig, a member that writes and then leaves for good has its lease name no epoch and its log slots deleted while the index keeps every document.
- AC-10: a settled epoch's slots go from the 1,024 above its fence down to its trim point in descending batches and its fence last, so a stop between batches leaves a prefix from the trim point and the fence; slots below the trim point and past the widest barrier stay.
- AC-7: the slots from the recorded trim point through the fence are deleted before the epochs are dropped; a later process numbers its first epoch above every one its lease names and no lower than the clock in milliseconds, even when its lease names none.

## Not in this slice

- A stop after two or more batches below a fence lets the next judgment fence lower, more than 1,024 slots under the old fence, which then stays: one blob an interrupted epoch, storage only.
- A successor's cached reader of a half-deleted epoch can find the next judgment's lower fence inside a run its cached header names and refuse that shard as corrupt until the epochs are dropped and the reader is rebuilt, about ten minutes.
- Deleting the fence last narrows, but does not close, the window in which a writer that only paused takes the fence's slot once it is gone; the order before this slice had the same window.

- A unit a split retired never publishes again; members never split an index, so the judge has no case for it, unlike the dead-node collector.
- Commits are read from each shard's own register, not a bucket manifest: members never put an index in a compact bucket.

- A departed member's quorum log (ebs indices on members) is not collected here.
- The fence comes before the lease is read again: a member the state dropped after a long pause that renews before the next fleet read can have its current epoch fenced. It is out of the state and its shards moved, so it writes nothing more; the serverless collector has the same order.
- A takeover that read the departed lease before the forget can place fence blobs after the delete in a log no lease names; they cost storage only.
- A departed member's log whose index tombstone the graveyard (500 by default) dropped, or whose head it holds on a shard that never publishes, is never collected; it is judged every six hours, with a warning.
- If the lowest live name is a member not running this pass (its fence not holding, an older build), nothing collects until it changes.
- A departed member whose lease names no epochs is pruned by the fleet read as before; a member back under the name after that numbers its epochs from the clock.
- Serverless nodes restarted under a stable `OSS_NODE_ID` have the same growth; the judge and the keeper are shared code, and wiring the pass there is a follow-up.
- Another member taking a head an earlier process of this member holds reads this member's lease, which names its live epochs too; whether that takeover fences a live epoch is unchanged here and left to check.
