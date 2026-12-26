# Reclaiming a deleted hybrid index's storage on Rust members

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a `hybrid` index deleted through Java (by a user, or by the [stock switch](../stock-switch/SPEC.md)'s rollback) leaves its bucket storage behind today: segment blobs, commit registers, landing records, shard heads and its settings record. Nothing reclaims them.

## Decision

Options brief `/mnt/project-files/stock-mode/m3-stock-delete-options.md` (project files), section "Decision". Two independent reviews agreed on the following:

- **Evidence:** an index counts as deleted only when its uuid is gone from the applied metadata and the state's graveyard holds it. Absence alone is not proof.
- **Who reclaims:** one designated member files a stock reclaim intent. It sits under its own prefix, keyed by the tombstone's time, and is written by conditional create.
- **Drains:** drains are one-shot, so there is no periodic LIST.
- **Missed deletes:** a persisted watermark covers deletes no member saw.
- **Writers:** a deleted index's writers are dropped without publishing.

The work ships in three slices: a (writers), b (intents, drain, purge), c (watermark).

## Acceptance criteria

- AC-1: (slice a) a member holding a copy of an index the applied state deleted lets the copy go without publishing it. This holds whether the copy is a writer, a replica's open shard or a close still owed. A close owed for any shard of that index, even one kept from an earlier state whose copy the member no longer holds, is forgotten with the state that deleted it and never retried; nothing more is PUT for it. A copy of an index that is merely absent from the state, with no tombstone, is closed as before, publishing what it holds. A restore copy of a deleted index already stops and lands nothing (stock switch slice 2a).
- AC-2: (slice b) once a deleted hybrid index's intent falls due, its shard prefixes and shard heads are gone from the bucket, and a later index under the same name keeps its own. Only one member files the intent. A member with no deletes makes no reclaim requests at idle, and a drain that fails waits longer each time, at most six hours.
- AC-3: (slice c) a hybrid index deleted while no member was up is reclaimed after a member next applies a state, at the cost of one watermark read plus one probe per tombstone newer than the watermark (a HEAD of shard 0's commit register, and on a hit one LIST a thousand of the index's keys for its shard count). A member taking over after the watermark moved past every tombstone probes nothing.

## Not in slice a

What the drop leaves is AC-2's: the storage itself. A writer whose pipeline is busy at the drop is released when its last group leaves, as a serverless delete releases it. A member that stops before it finishes applying the deleting state closes the copies its ledger still holds, publishing them (a narrow window; slice b's delay, longer than a state's publication, covers it). A publish pass already past its failed-slot check when the drop arrives finishes its PUTs: slice b's intent falls due well after the tombstone. The dropped shard's head is not given back; slice b's purge removes it, and until then a dead-log collector sees it held and retries.

## Not in slice b

Settings records stay. Both code reviews found that a snapshot taken before the delete still names the record, and a restore of it would lose the index's `index.serverless.*` settings if the record were gone; records are small and one is written per create. The intent keeps the record ids for a later sweep that can tell. Records a settings update replaced are not named at all.

Bytes in node-level packs and the node write log that the deleted shards referenced are left to the pack collector and log trimming, which members do not run yet (an open gap of stock members, not of deletes alone). The rig shows them: a few KiB a shard.

The designated member is the lowest node id among nodes announcing an `oss_storage_*` attribute. Stock node ids are new each start, so designation moves on restarts; the new holder lists the intents once. A member of an older build that is designated files nothing, and its deletes fall to slice c, as do deletes no member saw and an intent whose filing PUT failed.

An intent that cannot be read (corrupt, past its 4 KiB bound, a name or shard count out of bounds) is left with a warning, never retried as a failure. The retry wait (60 s doubled per failure, at most 6 h) and the 60 s margin on the delay are constants, not settings: neither changes what is kept.

A writer partitioned from the cluster that keeps writing past the delay is cut off by the heads going first; segments it PUTs after the purge stay until slice c's walk finds the uuid again.

## Not in slice c

The watermark (`<base>stock-reclaim-watermark`, a register holding the newest tombstone time handled) moves at a member's walk and after each clean drain, one conditional PUT when it moved, and never past a delete not yet filed: it moves only to the newest tombstone of a state the member noted while designated, or walked, with every delete up to it filed. A failed filing holds it and makes the next pass walk again, and so does a tombstone of an index the previous applied state did not hold (created and deleted between two states this member applied, so whether it was `hybrid` is unknown), and another member's conflicting write. Reviews found these gaps in earlier builds: a drain could move it with a state not yet noted, a failed filing let it pass the delete, a walk racing a failed filing could restore what the failure cleared, and coalesced states hid a delete.

Tombstone times come from whichever node managed the cluster, so a walk looks back ten minutes before the watermark (a manager whose clock was behind, two tombstones in one millisecond); those cost a HEAD each again. A watermark that cannot be read is left for an operator: the walk probes every tombstone and the watermark never moves, and reclaims go on. A conflict with another member's write makes the next pass walk again from what that member wrote.

Deletes of non-`hybrid` indices bring no drain, so their tombstones stay past the watermark until the next walk probes them once each: at most Java's 500, one HEAD each. A cluster's first walk probes every tombstone the graveyard holds (329 in the rig's long-lived cluster). A walk may file a second intent for a delete already filed live when the delay settings changed between the two; both purges are idempotent. An index whose shard 0 never published a commit register (no write ever reached it) is not found by the walk, though its other shards may hold storage: probing every shard, or a LIST on each miss, would cost a request a non-`hybrid` tombstone too, so this case is left to an operator. Settings records of deletes found by the walk are not known and stay. Deletes that fell out of the graveyard before any member walked (more than 500 since) are left to an operator.
