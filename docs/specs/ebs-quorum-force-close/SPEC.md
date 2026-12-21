# Quorum write log: closing an epoch that lost its seal quorum, on request

Status: built on 2026-12-20, after two design reviews. Found by the operator's EBS run on kind: one of its open findings.

## Problem

An epoch is closed by sealing it on a seal quorum, two of its three replicas ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) Q6). ADR 0901 Q2 promises to survive one failure. If a writer crashes with an epoch open and two of that epoch's replicas are then lost for good (two disks released or rebuilt, which brings a new incarnation id that is not counted), no seal quorum can ever form. The writer's own replica counts as one of the two.

Then three things stay stuck for good:

- the node name, because every later open must close the epoch first (`earlier quorum epoch N not closed: 1 replicas answered the seal, 2 needed`);
- every takeover of its shards, because a takeover replays through the same close;
- so those shards refuse writes.

This is two failures, outside what ADR 0901 promises. Acked entries may already be lost. Still, nothing gets the shards writable again short of editing the register by hand. The [retire fix](../ebs-quorum-retire/SPEC.md) prevents this for a clean stop. It cannot prevent it after a crash.

## Options

- **A. A forced close an operator asks for, accepting loss** (chosen).
- **B. The same close, done automatically after a grace.** Rejected by both reviews. A partition looks the same as two lost disks, and a zombie writer may still hold a write quorum on the replicas that did not answer.
- **C. Leave the wedge and document a manual register edit.** Rejected: error-prone, and it skips the recover step.
- **D. A, also with no replica answering (close at `None`).** Left out. Both reviews allowed it only with every replica answering with another incarnation. Replay of `closed(None)` for an epoch a shard head still names is untested.

## Decision

Two independent design reviews both chose A. Both found the same hole in the first draft: a lapsed lease is not a fence, because the quorum append path never reads it ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md): no clock decides safety). The decision below takes their fix.

- `force_close_epoch` is `close_epoch` with one difference. When fewer than a seal quorum answer with the fragment's incarnation, it may still close, but only when no write quorum of the epoch can form again. Every write quorum holds the writer's own copy and a peer (Q2), so that is proven when either:
  - the writer's own replica answered the seal (sealed, it refuses the old writer's appends, and every acked entry is on it), or
  - every other replica missing from the answers answered with another incarnation (a rebuilt disk refuses the fragment's appends and runs) or is named in `lost` by the operator.
- At least one replica must answer and hold an entry of the epoch (a forced close at no entry would drop the epoch whole: option D), and a replica named in `lost` that answers with the fragment's incarnation refuses the close. Otherwise the close is refused (`CloseError::Refused`) and the register is unchanged.
- Takeover (`close_open`) and a node's own opens never force. Only the route does. (Amended by [ebs-own-force-close](../ebs-own-force-close/SPEC.md): a node's own close of a previous process's epoch, at its open and in the reader of its own log, may close on its own copy's proof alone.)
- Route: `POST /_serverless/quorum_log/{node}/_close_open_epochs?accept_data_loss=true[&lost=a,b]`, on any node running the quorum log, behind the node's ordinary security like other `/_serverless/` admin routes. Without `accept_data_loss=true` it answers 400. If the named node's lease is live it answers 409, as a courtesy and not as the safety argument. It closes the open epochs oldest first and stops at the first that stays open, answering 409 then (200 when all closed). Each epoch answers `last`, `forced`, `answered`, `own_copy`, `wrong_incarnation` and `possibly_lossy` (forced and not the own copy). Each forced close logs a warning with the same fields.
- The register format does not change. `closed(L)` after a forced close with the own copy holds every acked entry, as an ordinary close does. With a peer survivor, acked entries above `L` that only the other peer held are lost, which is the loss the caller accepted.
  - One review asked for a marker in the register (forced, answering incarnation). It is not built: the other review did not ask for it, and the log line and answer carry the facts. It is a follow-up.
- Replay reads `[trim of L's holder, L]` from the one survivor. Its run is contiguous, because replicas refuse gaps and fragment starts. Until replay publishes, that run has one copy, so losing the survivor then wedges replay again.
- The own-copy proof is reached over the route only when the node's lease has lapsed while its process still answers as a replica. The likelier case, a node restarted on its own disk whose two peers are gone, is refused by the route (its lease is live) and still wedges its own opens; letting the node's own close use the own-copy proof is a follow-up.
- If another close wins the register race at another entry, the answer reports that close's `last` with no counts.
- ADR 0901 requires a model check for seal changes. The forced close adds no state the model lacks: a seal by every replica that can still accept an append, which the model's seal already is. Encoding the forced close and a zombie partition in `docs/model/quorum-log` is a follow-up.

## Acceptance criteria

- AC-1: with the writer crashed, its disk rebuilt, and a peer's disk lost, an ordinary close fails with `NoSealQuorum`. A forced close naming nothing is refused and writes nothing. Naming the silent peer, it closes at the survivor's last entry (`forced`, not `own_copy`, 1 answered, 1 wrong incarnation), and the node name opens and writes a new epoch.
- AC-2: the route refuses a call without `accept_data_loss=true` with 400.
- AC-3: a replica named lost that answers refuses the close, and the register is unchanged. A node with a live lease is refused with 409.
- AC-4: with no replica answering, even with all three named lost, nothing closes; nor when the replicas that answer hold no entry of the epoch.
- AC-5: when a seal quorum answers, the close is ordinary (`forced` false).
- AC-6: silence alone is refused, as in a zombie writer's partition (AC-1's first forced try); a replica answering within the seal timeout counts, one answering after it is silent.
- AC-7: with only the writer's own replica answering, the forced close loses no acked entry and needs no `lost`, and the old writer lands no further append.
- AC-8: the answer says `possibly_lossy` exactly when forced with a peer survivor.
