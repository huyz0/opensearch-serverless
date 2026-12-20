# 0905: The state group changes its members one server at a time

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900 slice 4, [ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) S8 step 5), 2026-12-10, after two independent design reviews that agreed on the design and on the changes folded in below (decision record at the end). No tie-break was needed.

## Context

Voters are fixed at start today: `Raft::new` takes the list, the host writes it into the identity file, and the node reads it from `serverless.state.voters`. A replaced EBS volume, an AZ loss, or a move of a range (ADR 0900: split and move are membership changes) need a group to add and remove members while it serves. The simulation, the WAL and the snapshots must still hold.

## Decision

### M1. A configuration is a log entry, effective when appended

`Op::Member(MemberOp)` with `AddLearner { id, node }`, `Promote { id }` and `Remove { id }`. The group's configuration (voters, learners, each with its node name) is the one in the **latest config entry of the log, committed or not**, else the snapshot's, else the bootstrap list. This is the single-server change of the Raft dissertation (section 4.1): any two consecutive configurations differ by one server, so their majorities intersect and no joint consensus is needed. A truncated config entry reverts the configuration to the one before it, computed again from the log.

### M2. One change in flight, and none before the term has committed

A leader refuses a member op (`Refused("membership change in flight")`) while its latest config entry is above its commit index, and (`Refused("no entry of this term committed yet")`) until its first entry of the term has committed, so the previous term's pending change is settled first. `AddLearner` of an existing member, `Promote` of a non-learner, `Remove` of a non-member, a change that would leave 0 voters, and an id already used (M3) are refused. Any voter count from 1 to 7 is allowed: a single-server change is safe at every size, and a replacement (3 voters to 4 to 3) must pass through an even count. Start-up still takes 1, 3 or 5.

### M3. Ids are never reused

A removed id stays removed: the group keeps the ids it has ever had in its configuration entries (a bounded set, one `u64` per change). A new node gets a new id. A stale replica of a removed id, or a wiped one, can then never be mistaken for the member it was.

### M4. Learners receive, they do not count

A learner gets appends and snapshots like a follower; it is excluded from the commit quorum, the ReadIndex quorum, CheckQuorum, and from elections: it never campaigns and never votes. `Promote` is refused unless the leader's match index for the learner is at least its commit index when the op is proposed, so a slow learner is never promoted into the quorum.

### M3a. A joiner starts unconfigured

A replica started on an empty directory with no bootstrap list (the node setting says `join`) is *unconfigured*: it never campaigns, never counts itself a quorum of one, and accepts `Append` and `SnapChunk` from any signed sender until a configuration (a log entry or a snapshot) names it. `serverless.state.voters` is read only when a directory is new and the node is a bootstrap member; a joiner takes the setting `serverless.state.join = true` and no list. A wiped replica of a *current* member is not covered by M3: it restarts empty under the same id and may have forgotten a vote or acknowledged entries. Only the node-level marker (ADR 0904 T6) covers it, and the identity check keeps that part: the directory's id must be in the recovered configuration.

### M5. Removing the leader, and the removed replica

A leader may remove itself: it proposes the entry, keeps leading and serving reads until the entry commits, counts itself out of the new quorum (its own `stable` counts only if it is a voter), sends one more append so the commit reaches the others, and steps down; the group then waits an election timeout (no leadership transfer in this slice). It proposes nothing after appending its own removal. A replica that applies its own removal stops (`Action::Removed`): the host finishes, the node frees the slot and keeps the directory. The leader keeps replicating to a removed id, without counting it, until its match reaches the removal index, so the replica applies its own removal and stops. After that the others ignore messages from ids in the ever-removed set, so it cannot disrupt elections (pre-vote and stickiness stay). Messages from an id that is in a replica's log or snapshot but not yet in its configuration (a promotion it has not received) are still answered, so such a node can win without a liveness gap.

### M5a. Every count uses the configuration

Commit counting, ReadIndex acknowledgements, CheckQuorum's active set and the election tally filter by the current voter set; `next`, `matched`, `acked` and `active` are created and pruned on every configuration change; the senders list is voters plus learners plus removed-still-replicating ids. A read acknowledged only by a since-removed node does not count.

### M6. Persistence

The configuration is part of the snapshot's metadata (voters, learners, node names, ever-used ids) as of the snapshot's own index, the latest config entry at or below `applied`, never an uncommitted one above it. Recovery takes the newest snapshot's, then the config entries of the log retained after it; a snapshot install that keeps the log recomputes the same way, and one that drops it takes the snapshot's alone. Compaction never cuts a config entry above commit. The configuration is outside `Kv`; its changes are log entries, so they enter the running digest through their op fingerprints (a snapshot's configuration cannot be checked against the digest: it is a one-way hash and the log that made it is compacted). A configuration is checked when it is read (`Members::check`: voters and learners disjoint and never-removed ids, within the size limits, names only for members), a snapshot is written from the configuration as of its own index only (planted fault `SnapBug::ConfigNotAtIndex`, caught by the replicas' pairwise comparison of the configuration at a shared index), and the residual is a self-consistent configuration that is wrong on every replica alike, which only the log's own config entries above the snapshot could expose. The WAL op codec gets a new tag and the format a version bump. The identity file keeps the replica's id and the bootstrap voters, written once; its check on a later start compares only the id, because the list changes. The node's `serverless.state.voters` is read only when the directory is new.

### M7. Reaching the new member

A config entry carries each member's node name, so peers are known from the log. The core emits `Action::Members(Vec<(id, node)>)` whenever the effective configuration changes; the node service gives it to the outbound lanes (start or stop a peer's sender) and to the handlers' sender-to-voter map. A receiver's sender-to-voter map accepts the union of the old and the new configuration during a change, because a new peer's first append can arrive before the receiver has applied the change. The client's member list is refreshed from `Query::Members` (a ReadIndex read of the configuration); the leader cache and hints continue to work.

### M8. Verification

The simulation gets a membership workload: add a learner on a new id, wait for catch-up, promote, remove an older member, at most one in flight, under the nemesis (partitions, crashes, lost unsynced tail, snapshots every few entries). It checks: at most one config entry above commit on any leader; every commit counted in the then-configuration; configurations of any two replicas at one log index equal; the linearizability checker still passes; a removed replica never wins an election. Also: a joiner on an empty directory never elects itself, a crash between a config entry's append and its sync, compaction between a config entry's append and its commit, a snapshot install that carries the configuration, a wiped member directory, a removed node's stale messages at a higher term, and "at most one config entry above commit" on every log. Planted faults to be caught: counting learners in quorums, allowing two changes in flight, taking effect at commit instead of append, no revert on truncation, a snapshot that stores the effective instead of the committed configuration, promoting a learner that has not caught up, a joiner that bootstraps itself, non-voter acknowledgements counted in reads, a stale configuration used for CheckQuorum, reusing an id.

## Consequences

Config entries are in the log forever until compaction; the snapshot holds the result. A group cannot change by more than one voter per step; replacing a node is three steps (add as learner, promote, remove the old one), each a log entry and a round trip, which is cheap against the rate of such changes. Nothing is stored in the object store.

## Decision record

Two independent reviews. One was asked to decide seven questions without the ADR; the other to find what was wrong with the plan. Agreed: single-server changes over joint consensus, configuration in the log effective on append with a revert on truncation, one change in flight and none before the leader committed an entry of its term, learners excluded from every count, ids never reused, the configuration in the snapshot, the identity file reduced to the id plus bootstrap list. Folded in from the second review: any voter count 1 to 7 (the first draft refused even counts and so refused every replacement), the unconfigured joiner (M3a), configuration-filtered counts (M5a), telling a removed replica it was removed, the three snapshot and restore paths, and the union of configurations in the node's sender map. The first review would have used a full-set config entry and automatic promotion; this ADR keeps explicit deltas (each change names one id) and an explicit `Promote` with the catch-up guard. Spec-level, not built here: the feed of a joiner restored from a snapshot starts at the snapshot index, so readers prefer the leader or an old member for a while.

## Addendum: data groups follow the root's members

Two independent reviews agreed. Group 1's members stay the operator's; every other group converges to them without anyone asking. Each node runs one driver thread; for each group it leads (never group 1) whose range the root's map names and that has no split pending, it reads group 1's configuration (`Query::Members`, ReadIndex) and proposes at most one change per pass: promote a learner that is a root voter; else add a root voter, with the name group 1 holds, that the group never held (two learners at most); else remove an id group 1 removed (itself last). A failed read changes nothing; removal is only for ids group 1 removed (permanent), never for absence; a stuck learner is not removed (a removed id is never added again). The replica id is the node's group 1 id in every group. `serverless.state.membership.auto` (default on) and `membership.interval_millis` (5 s) control it; idle cost is a comparison of two in-memory sets and one group 1 read per pass, no S3.
