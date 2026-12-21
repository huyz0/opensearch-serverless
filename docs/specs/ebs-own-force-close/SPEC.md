# EBS: a writer restarted on its own disk closes its stuck epoch itself

Status: decided 2026-12-21 (two design reviews agreed on the close, a third decided the write hold), from the kind run's follow-up to [ebs-quorum-force-close](../ebs-quorum-force-close/SPEC.md).

## Problem

A writer restarted on its own intact disk must close its previous process's open epoch before it reads its own log for a takeover or opens a new epoch. The close needs a seal quorum, two of three replicas answering with the fragment's incarnation. When both peers of that epoch are gone (their disks rebuilt, or the nodes silent for good), it never gets one, and the node can never write again. The operator route ([ebs-quorum-force-close](../ebs-quorum-force-close/SPEC.md)) refuses a node whose lease is live, which this one is.

## Decision

The writer's own close of a previous process's epoch may close without a seal quorum on the own copy's proof alone ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) Q2: every ack needs the own copy, and every write quorum contains it).

- **Proof.** The writer's own replica answered the seal with the fragment's incarnation, and that incarnation is the one of the journal this process holds (`close_own_epoch`, `Force::own`). For safety, peers' state does not matter: once the own copy is sealed, no write quorum of the epoch forms again, and every acked entry is on it, so `closed(L)` at its last entry loses none. Entries only peers held were never acked. An own copy holding nothing closes the epoch empty: nothing in it was acked.
- **Waits for a peer that is only away.** Every peer that did not answer must have answered another incarnation or hold no live lease (`close_own_epoch`'s `lapsed`, the writer's view of the leases). A silent peer whose lease is live, as in a rolling restart, is waited for: the close is refused and retried, and the ordinary close then re-replicates the tail. This is liveness, not safety (the code review asked that the forced path not fire after one seal timeout).
- **Never a peer's word.** In this mode, answers from peers alone never close (a peer survivor's close can lose acked entries; that stays with the operator route). An own copy on a new disk answers another incarnation and proves nothing.
- **Only a previous process's epoch.** The node's own open (`close_earlier`), the reader of its own log for a takeover (`QuorumSource::with_own_copy`), and the committer's upkeep (`QuorumLog::close_previous`) use it. An epoch this process ended is never forced: its shards are open, and its tail would stay on one copy under new writes.
- **Closed without waiting for a write.** The kind re-run found a node restarted on its own disk whose shards had moved away while it was down: it took no write, never opened, and so never closed, while the node now owning one of its former shards could not replay it ("1 replicas answered the seal, 2 needed"). The committer's upkeep now closes a previous process's open epochs once, before any open: one register read a try, retried after the open backoff while a close fails, none once done. The same proof applies, and the shards' new owners replay the closed epoch from the own copy and publish before serving writes.
- **Ordinary first.** The forced path is taken only when the seal finds no quorum, inside the same close: with a quorum, the close is the ordinary one and re-replicates the tail as before.
- **The tail on one copy.** After such a close, the epoch's unpublished tail is on the own disk only, until the shards that hold it publish. The third review required that no new write be acked on those shards before that publish. That holds already: a shard opened after a restart replays its log, the closed epoch included, and publishes the result before it serves a write (`crates/node/src/writer/takeover.rs`, "the result published under the new head's term before the shard serves a write"). A forced close is never done for an epoch whose shards this process holds open (above).
- **Observable.** `closed_own_forced` in the writer's quorum log stats (counted in `closed` too), on both paths; the takeover path also logs a warning with the epoch and its last entry. The node builds the takeover reader's proof from its committer (`NodeLogCommitter::quorum_own_copy`), the same call the rig tests use.

## Reviews

- Two independent reviews both chose the own-copy proof only, at the own open, with no grace period and no distinction between silent and rebuilt peers (a clock never decides safety, and silence is irrelevant once the own copy is sealed), the incarnation tied to this process's journal, and the empty close allowed. Both rejected relaxing the route for a live node.
- They differed on whether new writes must wait for the old tail's publish. A third review required the hold (a takeover past an unreadable tail would strand later writes). It is met by the takeover order above; no new mechanism.
- Residual risk, outside the model: two physical copies of one journal with the same incarnation (a volume snapshot restored while the original runs, or a node rolled back to an old snapshot of its disk). With peers silent, nothing detects the stale copy. An operator never restores a node's disk from a snapshot while it may run.

## Acceptance criteria

- AC-1: a writer restarted on its own disk with both peers of its open epoch rebuilt, or both silent with their leases lapsed, closes the epoch at its own copy's last entry and counts `closed_own_forced`; once peers answer again, the old process's appends to that epoch no longer land. While a silent peer's lease is live, nothing is forced.
- AC-2: with its own copy on a new disk and one peer answering, nothing is forced and the register is unchanged; asked directly, a peer's answer alone never closes, nor does an own copy answering with another incarnation than the one asked for.
- AC-3: with a seal quorum the close is the ordinary one (not counted); an own copy holding nothing closes the epoch empty.
- AC-4: an epoch this process ended is never forced, by its open or by the reader of its own log built as the node builds it.
- AC-5: a take of the node's own log with both peers silent and lapsed fails without the own copy's proof and, by a later process on the same disk, replays every acked record, counted and reported once at the epoch's last entry.

- AC-6: a restarted writer that takes no write closes its previous process's epoch at upkeep; while a silent peer's lease is live it does not, and makes no register request until its backoff passes; with nothing open it is done after one read and makes none again.

## Not covered

- The model check of the forced close and a zombie partition in `docs/model/quorum-log` (ADR 0901 asks for one on seal changes); the forced close adds no new step to the model's seal.
- A booted test (the kind re-run covers a node restarted on its own disk).
