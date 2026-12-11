# EBS state role: the replicated register group

## Serves

[ADR 0902](../../adr/0902-the-state-role-is-a-raft-group-of-registers.md), slice 1 of the state role (ADR 0900 slice 4): one Raft group of per-key linearizable registers, as a sans-IO core with a deterministic simulation and a linearizability checker. Later slices (persistence, transport and client, change feed, membership change, ranges) are listed in the ADR and get their own specs.

## Change

- New crate `oss-state`: `Raft` (`step(Input) -> Vec<Action>`), `Kv` (the registers), `Op`, `Query`, `Reply`.
- `oss_blob::register::bump_generation(generation, random)`: the generation after one, with the random draw supplied, so a replicated state machine applies the leader's draw on every replica.
- `oss_state::sim` (feature `sim`): `Sim`, `SimConfig`, `Chaos`, the checker (`lin`), and `SimStore`, a `StateStore` over a simulated group.

What does not change: no caller moves, no blob format, no request pattern; the crate makes no object-store request and the group is not wired into a node yet.

## Acceptance criteria

- AC-1: Under message loss, duplication, delay and reorder, whole, one-way and leader-targeted partitions, crashes that keep a random prefix of unsynced writes, restarts and replicas ticking at different rates, over many seeds, no two replicas lead one term, replicas that applied the same index applied the same entries, and logs match.
- AC-2: In the same runs, with clients that time out, the recorded history of every key is linearizable; an outcome that is unknown is allowed to take effect at any later time or never.
- AC-3: A read is answered only after the leader has committed an entry of its own term and a quorum has answered a round sent after the read arrived: a leader cut off from the others, while another has been elected and has overwritten the key, never answers with the old value; with the quorum round removed it does.
- AC-4: No vote, append reply or vote request leaves before the persist that records it is synced, and a vote is written to disk: with either removed, the simulation finds a violation.
- AC-5: A follower replaces an entry that conflicts with the leader's: with that removed, the simulation finds a violation.
- AC-6: The group behind `SimStore` passes the `StateStore` conformance kit (`check`, `check_shared`, `check_size_bound`).
- AC-7: A request that did nothing (`NotLeader`, `Busy`, `Refused`) is told apart from one that may take effect (`Ambiguous`): a leader that loses leadership answers every waiting write `Ambiguous` and every waiting read `NotLeader`.
- AC-8: An append message holds at most `max_batch_entries` entries, a leader answers `Busy` past `max_uncommitted_bytes`, and the registers refuse a write past `max_bytes` without changing anything.
- AC-9: One seed makes one run: two runs with the same seed end in the same terms, digests and counts, and a different seed does not.
- AC-10: A first generation is the same on every replica for the same entry (the leader draws it), and a swap from an absent register uses the entry's draw.
- AC-11: The crate names no object-store type, so it makes no object-store request.

- AC-12: A replica restarted from its disk gets back its vote and term and every entry that was synced, with truncations applied; the log rolls to a new segment at its limit and recovers across segments.
- AC-13: Bytes written but not synced may be lost at a crash, and a torn last frame is cut off at the next start; the log then goes on from the cut.
- AC-14: A bad frame before the log's end, an entry whose index does not follow, and a hard state going back in term make the replica refuse to start; a failed sync is an error the host treats as fatal (the replica stops and restarts).
- AC-15: Under the rough simulation with small segments and failing syncs, nothing in AC-1 and AC-2 breaks; with a sync that does not sync, a new segment not made durable, or a truncation never written, the simulation finds a violation.
- AC-16: A snapshot file holds the registers at an applied index and is a snapshot only if it ends in a valid trailer; a torn, garbage or oversized file is ignored and the newest valid one is used; pieces copy a file and a piece that does not continue it is refused.
- AC-17: Once a snapshot is durable the replica drops the log it covers (in memory and whole segments on disk); a restarted replica loads its newest snapshot, keeps the log after it when the entry at the snapshot matches, and otherwise rebases the log on the snapshot. Compacting before the snapshot is durable, or trusting a file with no trailer, makes the simulation find a violation.
- AC-18: A follower behind the leader's log floor is sent the snapshot in bounded pieces, resumes at the offset it reports, installs it, and goes on from there; replicas hold equal registers at equal indices.
- AC-19: The segment files keep enough to recover after old ones are deleted: each opens with the log's last index, a cut below the oldest segment's start is taken as replacing deleted entries, a cut below a snapshot rebase is corruption, and a newest segment that lost its start is replaced by a fresh one.
- AC-20: Under the rough simulation with small segments, frequent snapshots, small pieces, crashes, partitions and failing syncs, nothing in AC-1 and AC-2 breaks and snapshots are installed from leaders.
- AC-21: Every replica message, client request and reply has one byte form; every encoded value decodes to itself, no strict prefix or extension of one decodes, counts larger than the bytes left, unknown kinds, bad booleans, invalid UTF-8 and oversize input decode to nothing, random bytes never panic, and the simulation sends every message through that form.
- AC-22: A replica runs against a real directory: the file disk appends, reads, truncates, syncs and refuses names that are not plain files; a host elects, replicates, restarts from its disk, and catches a lagging replica up by snapshot; one batch of inputs costs one sync round; a failed disk finishes the host; a directory keeps its replica id and member list and refuses a log with no identity file.
- AC-23: Three replicas on real signed transport servers and real directories serve the register conformance kit through the `StateStore` client, including a 16 MiB value, with no S3 request.
- AC-24: Stopping the leader elects another; sixty further writes, a snapshot, and a restarted member catching up by snapshot lose nothing; a caller that is not a voter or names another group is refused, and a group with every member down is an error inside the client's deadline.
- AC-25: The role's settings (`serverless.state.*`) are persisted node settings, the role is off by default, out-of-range values and a heartbeat over half the election timeout are refused.
- AC-26: A node boots the role only when `serverless.state.enabled` is on: the two actions, each on a lane of its own, then exist and a voter that is the only member elects itself and serves a write and a read over the signed transport, from its directory after a restart; with the role off the actions are unknown. The voter list must have 1, 3 or 5 distinct members including this node. A directory holding no identity file (empty, gone, or only a lock file or `lost+found`) while the marker beside it, on a filesystem as durable as the directory's volume, (`<dir>.opened`) stands is refused at start.
- AC-27: A reader resumes from an apply index: `Query::Changes{after,prefix,max}` answered through ReadIndex returns, in log order, one change (index, key, generation or none for a delete) for each entry that applied a create, swap or delete under the prefix (a conflicting write is not a change), a token to resume from (the last change's index when the page is full, else the apply index), and `TooOld` when changes after the token may have been dropped or the token is ahead of the replica's apply index (a `max` of 0 asks for the head: no changes and the current apply index, which a reader takes before listing the registers and resumes from; a page also stops after 1 MiB of keys) (the feed holds the newest `feed_events` / `feed_bytes`, and starts from the snapshot on a restarted or caught-up replica). The same change carries the same index, key and generation on every replica, and the feed reaches a client over the real transport as `GroupStore::changes`.
- AC-28: The group changes its members one server at a time (ADR 0905): a member change (`Op::Member`: add a learner, promote it, remove a voter) is a log entry, in effect on append and taken back if the log is cut; at most one is in flight and none starts before the leader committed an entry of its term; a learner never counts toward a commit, a read round or an election and is promoted only once caught up; a replica with no configuration (a node booted with `serverless.state.join` seeds and its own `serverless.state.id`, never with `voters` as well; no seed holds its id) never campaigns and learns the first one from the log's first entry; a removed replica is told of its removal, stops, and its directory is marked so it is not opened again; ids are never reused; a snapshot carries the configuration as of its index. A rolling replacement of every original voter under crashes, partitions, lost messages, snapshots and a failing disk stays linearizable and every replica agrees on the configuration at each committed index; each planted fault (learner acks counted, two changes in flight, no term guard, no revert on a cut, early promotion) is caught. Over the real transport a new server joins, is promoted, a voter is removed and the group keeps serving.
- AC-29: A group serves a key range (ADR 0906): `Op::Range` (`Init`, `Split`, `Shrink`, `CancelSplit`) sets bounds and a pending split as replicated state outside the registers, carried in snapshots (`OSS3`) and the replica fingerprint; a write or read outside the bounds answers `WrongRange` and in the frozen upper half of a pending split `Moving`, both definite (nothing applied), and a listing shows only what the group serves; a split is refused when one is pending, outside the range, with a used child id or bad replicas; every replica that applied the split cuts the same child (digest and count fixed by the entry; a replica whose frozen keys differ makes none), as registers with their generations and bounds `[at, end)`; `Shrink` of the pending child ends the range at `at` and drops the frozen keys, of any other child does nothing; `CancelSplit` lifts the freeze. A child group whose replicas start from their cuts (a snapshot at index 1) elects, serves its half with the generations the parent gave and refuses keys below it. Planted faults (frozen half takes writes, a snapshot leaving the pending split out) are caught.
- AC-30: `crates/state/src/ranges.rs` (`RangeStore`) routes keys over the root map (`ranges/<start>`) to data groups, walks a listing across ranges in order, and drives a split: the root create is the commit point, a driver resumed after a stop finishes it, a child that never serves is aborted (tombstone, then `CancelSplit`), and a parent that shrinks before the child serves loses the upper half (planted fault, caught). Under message loss, duplication and a crashed replica no acknowledged key is lost.
- AC-31: A host announces a split it applied (`Out::Split{child,replicas,kv}`, once per pending split, again after a restart) and `Host::seed` makes a fresh directory that starts the child from the cut (snapshot at index 1 term 1, then identity; no identity means an unfinished seed).
- AC-32: A node runs many groups: its two actions route a frame by its group (`GroupSet`), a split makes each replica start the child from its own cut in a directory beside the state directory (`ChildStarter`, reopened at boot), a range operation is taken only from a member of the group, and `NodeGroups` gives `RangeStore` the groups over the transport; three nodes split a range over the real signed transport and keep serving both halves.
- AC-33: `serverless.state.backend` (node setting, `blob` by default, `group`) sends the schedule, monitor, alert, anomaly-detection marker and ip2geo registers (not the plugin host's `state.*` operations or change announcements) to the boot state group named by `serverless.state.voters`, which a data node that is not a voter may list; the plugin state is installed before any registry is built, its calls counted. The shard heads and commit registers stay on the object store. Limits: the setting must be the same on every node and changed only with the cluster down (no migration, no mixed-backend refusal yet); the group's memory caps total register bytes; the boot group must not split while it holds plugin registers.
- AC-34: A leader does not commit an entry of an earlier term by counting its copies (figure 8): fed by hand, three of five holding a term-2 entry at index 2 leave the commit below 2 until a quorum holds the leader's own entry; the planted `CommitOldTerm` fault commits at 2 and is caught. Registers on the group are counted apart from the object store (`state_group_ops`).
- AC-35: A group client whose call ran out its deadline fails the next calls at once for `cooldown` (1 s by default), so a down group holds no caller for the whole deadline each time; calls after the cooldown try again.

## Test plan

- AC-1, AC-2: `crates/state/tests/sim.rs`: a calm group, one and five replicas, 40 rough 3-replica seeds and 20 rough 5-replica seeds, progress after the chaos stops.
- AC-3: `a_deposed_leader_never_answers_a_stale_read`, `the_stale_read_is_served_without_the_quorum_round`.
- AC-4, AC-5: `answering_before_the_persist_is_synced_is_caught`, `a_vote_that_is_never_written_down_is_caught`, `a_follower_keeping_an_entry_that_conflicts_is_caught`: each planted fault was put in, seen to fail, and is a test that it is found.
- AC-6: `crates/state/tests/conformance.rs`.
- AC-7, AC-8, AC-10: unit tests in `crates/state/src/raft/tests.rs` and `crates/state/src/kv/tests.rs`.
- AC-12 to AC-14: `crates/state/tests/wal.rs`.
- AC-16: `crates/state/tests/snapfile.rs`.
- AC-17 to AC-20: `crates/state/tests/snapshot.rs` and `crates/state/tests/wal.rs`.
- AC-21: `crates/state/tests/wire.rs` and the simulation in AC-20.
- AC-22: `crates/state/tests/fsdisk.rs` and `crates/state/tests/host.rs`.
- AC-23 to AC-25: `crates/node/src/state_role/tests.rs` and `settings.rs`.
- AC-27: `crates/state/src/raft/feed_tests.rs`, the simulation's `check_feeds`, `crates/state/tests/wire.rs`, and the conformance test in `crates/node/src/state_role/tests.rs`.
- AC-28: `crates/state/tests/members.rs`, `crates/state/src/members.rs`, `crates/state/src/raft/membership.rs`, the simulation's `check_members`, and the transport test in `crates/node/src/state_role/tests.rs`.
- AC-29: `crates/state/tests/range.rs`, `crates/state/tests/range_edges.rs`, `crates/state/src/range.rs`, the range parts of `crates/state/src/kv.rs`.
- AC-30: `crates/state/tests/ranges.rs`, `crates/state/src/ranges.rs`.
- AC-31: `crates/state/tests/host_split.rs`, `crates/state/src/host/mod.rs`.
- AC-32: `crates/node/src/state_role/tests/split.rs`, `groups.rs`, `children.rs`, `node_groups.rs`, `handlers.rs`.
- AC-33: `crates/node/src/state_role/tests/plugins.rs`, `backend.rs`, `crates/node/src/boot/config/local_copy/state_role.rs`, `crates/node/src/cost_stats.rs`.
- AC-34: `crates/state/src/raft/figure8_tests.rs`, `crates/node/src/cost_stats_tests.rs`.
- AC-35: `crates/node/src/state_role/tests/breaker.rs`, `client.rs`.
- AC-26: `crates/node/tests/ebs_state_role_boot.rs`, `crates/node/src/boot/config/state_role.rs`, `crates/node/src/boot/copy_confirm/state_role.rs`.
- AC-15: `crates/state/tests/sim.rs` (rough runs use 2 KiB segments and 0.3 percent failing syncs; `a_sync_that_does_not_sync_is_caught`, `a_new_segment_not_made_durable_is_caught`, `a_truncation_never_written_is_caught`).
- AC-9, AC-11: `one_seed_makes_one_run`, `the_crate_makes_no_object_store_request`.

## Not in this slice

Registers on disk, snapshots, log compaction, InstallSnapshot (ADR 0903 P5), transport, client, change feed, membership change, ranges, lease reads, follower reads. The registers are in memory and the log is never compacted, so a restarted replica re-applies its whole log as the leader tells it the commit index.
