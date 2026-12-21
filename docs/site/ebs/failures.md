# Failures and limits

What happens to an `ebs` index when something breaks, what exposure remains, and what is not built yet. The mechanisms are in [EBS mode design](design.md). Times are from booted tests in the sandbox (provisional): lease lifetimes there are seconds, not the production default.

## The guarantee

An acknowledged write survives the loss of any one zone, before and after it is published. Before publish it is in the quorum log on two zones; after publish its files are on `copies.min` nodes in `min_zones` zones, and the log is trimmed only after that. In every zone-loss run of the test fleet, no acknowledged document was lost and the bucket held no segment object ([zone-loss results](../../specs/ebs-accept/RESULTS.md)).

## What each failure does

| Failure | What the system does | Seen in tests (provisional) |
|---|---|---|
| One quorum log peer is slow | The acknowledgement rides on the other peer | p99 6.2 to 10.1 ms at one writer |
| One peer fails or stays behind | After `roll_after_seconds` (30) the writer rolls to a new epoch without it and publishes every shard | about 100 ms stall per roll |
| The writer node crashes | A successor raises the log's epoch floor, seals on 2 of 3 replicas, recovers to the sealed last entry, closes the epoch and replays | under 0.8 s for a minute of writes |
| The writer crashes and two of its epoch's three replica disks are then lost for good | No seal quorum can form, so the node name and every takeover of its shards stay refused. An operator closes the epoch with `POST /_serverless/quorum_log/{node}/_close_open_epochs?accept_data_loss=true`, naming in `lost` any replica that no longer answers; see below | tested in the writer's quorum log suite |
| A holder's zone is lost | Writes go on; repair copies the lost copies back up to the rule from survivors | 0 refused writes; copies back in about 6 s for a tiny shard |
| The writer's zone is lost, three zones | The successor opens a degraded epoch with both peers in the one remaining other zone, so every acknowledgement is still on two zones | writes resume 2.4 s after the loss; 1 in-flight write refused |
| Same, with `degraded_zones` off | The open is refused (too few zones); writes answer 503 until the zone returns | writes resume about 4 s after the zone's nodes restart |
| The writer's zone is lost, four zones | An ordinary epoch opens on peers in two other zones | writes resume 2.4 s after the loss |
| A shard cannot publish (holders short) | Unpublished records pin the log; past `max_unpublished_millis` (10 min) or 16 GiB a node, writes answer 429. Health is `yellow` and says why | |
| A file of the current commit has no copy anywhere | The index goes `red` and refuses writes until an operator acts | by design; never seen in runs |
| Disk corruption | Copies are checked as they are made; the optional scrub re-reads pinned files and repairs a bad one from a peer | scrub is off by default |
| A disk fills | The node reports a full disk class: ranked last, no new copies past the flood stage, unasked copies shed past the high mark | |
| The state role loses quorum (registers on `group`) | Register calls wait; with leases on the group every node is fenced until the group is back, and the lease reaper waits out a grace before revoking anyone | |
| An old binary joins | `ebs` descriptors, manifests and pin logs use forms older parsers refuse, and turning the mode on, a create or a new writer head is refused while a live node lacks the capability | |

## Closing an epoch that lost its seal quorum

`POST /_serverless/quorum_log/{node}/_close_open_epochs?accept_data_loss=true[&lost=n1,n2]`, on any node running the quorum log, closes the open epochs of `{node}`. It first tries an ordinary close. If that fails, it closes with the replicas that answered, but only with proof that no write quorum of the epoch can form again:

- the writer's own replica answered the seal: every acknowledged entry is on it, so nothing acknowledged is lost, and the seal fences the writer; or
- every replica that did not answer either answered with another incarnation (its disk was rebuilt) or is named in `lost`.

Silence alone never counts, because a partition looks the same as a lost disk. Before naming a replica, check that its disk is gone for good and that the writer's process is stopped. A node with a live lease is refused with 409.

The answer lists, per epoch, `last`, `forced`, `answered`, `own_copy`, `wrong_incarnation` and `possibly_lossy`. `possibly_lossy` is true when the survivor is a peer: acknowledged entries that only the other peer held, above `last` and not yet published, are lost. Until replay publishes, the closed epoch has one copy. With no replica answering, or none holding an entry of the epoch, nothing closes. The call answers 409 while an epoch stays open.

A node restarted on its own disk needs no call: when its epoch's peers are gone (rebuilt, or silent with their leases lapsed), it closes that epoch itself on its own copy, which holds every acknowledged entry, and its shards publish what they replay before taking writes. A silent peer whose lease is still live is only away, as in a rolling restart, and the node waits for it. `closed_own_forced` in the writer's quorum log stats counts these closes, and each is logged as a warning. A node restarted on a new disk cannot: stop it, then make the call.

## Exposure that remains

- **The repair window.** With 2 copies in 2 zones, losing both holders' zones inside the repair window loses committed data, the same exposure as stock OpenSearch with one replica. The window is lease expiry plus the grace `cluster.routing.allocation.unassigned.node_left.delayed_timeout` (1m) plus copy time. Set `index.serverless.copies.min: 3` or `index.serverless.copies.spare: 1` to narrow it.
- **Degraded epochs.** While a zone is lost, a writer's epoch can be closed only with the one other zone; losing that zone too stops the writer until one returns.
- **Three zones with degraded epochs off.** Losing the writer's zone stops its writes until the zone returns.

## Not built yet

| Missing | Today |
|---|---|
| Restore into an `ebs` index | 501; a snapshot of an `ebs` index restores into `hybrid` with `index_settings` |
| CCR follow of an `ebs` leader | 501 |
| `_clone`, `_split`, `_shrink` of an `ebs` index, and index splits of an `ebs` shard | refused |
| Changing an index's storage mode | set at create only; reindex into a new index |
| A cluster with no object store at all | the cluster settings and the formation record stay in the bucket |
| Removing state role voters automatically | the root group's members change only through `PUT /_serverless/state/members`; the `platform` source only adds |
| A default for `serverless.storage.ebs.enabled` | off; to be decided from end-to-end measurements |

## Not measured on real infrastructure

Every number on these pages comes from one sandbox with emulated round trips and an emulated object store. Still to measure on a quiet multi-zone fleet: real EBS fsync latency, read latency from holders against object-store ranged GETs, cross-zone read bytes per query, and repair time for large shards. Two results are not explained yet: a 19 to 20 s visibility stall past the tail's bound (seen in every mode) and a GET-rate difference between gate modes in the refresh-gate runs.
