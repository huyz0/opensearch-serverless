# TLA+ model of the quorum write log

[QuorumLog.tla](QuorumLog.tla) models one writer node's quorum write log as built on `feature/ebs-mode` ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md); [ebs-quorum-takeover](../../specs/ebs-quorum-takeover/SPEC.md) D1, D2, D4, D9; [ebs-quorum-roll](../../specs/ebs-quorum-roll/SPEC.md); [ebs-quorum-upkeep](../../specs/ebs-quorum-upkeep/SPEC.md)). It is the model check ADR 0901 asks for before `ebs` is accepted. The spec and its evidence are in [docs/specs/quorum-log-model](../../specs/quorum-log-model/SPEC.md).

## What it models

- **Register:** per epoch `none`, `open(set, incarnations)`, `closed(L)`, `gone`. An open is one CAS, allowed only once every earlier epoch is closed (as `open_epoch` closes them first). One fragment an epoch: in-epoch ensemble change is not built, and a roll is "end the epoch, open the next on another set".
- **Replicas** (`decide.rs`): incarnation, seal floor, highest epoch, dropped (forgotten) epochs; per epoch `start`, `last`, `lac`, `trim` and the entries. Appends and recovers name the incarnation the register recorded; appends are refused at or below the floor or below the highest epoch, recovers only on a sealed epoch; contiguous runs, identical bytes on retry, entries below the trim dropped. A seal raises the floor and answers `last` (at least `trim - 1`), `lac`, `start`, `trim` and the incarnation.
- **Writer processes** of the node, several at once (a restart in place, a zombie): write, append to the own copy and the peers (an answer may be lost; a peer gets the newest frame from memory and earlier ones only while the own copy still holds them, as plan.rs reads them back from the own journal), ack the contiguous prefix on the own copy plus one peer, publish the acked prefix (trim rides later appends at the publish point), end the epoch (roll), open the next.
- **Closers** (successors on other nodes, and processes between epochs): seal, decide `L` = highest `last` of any 2 answers with matching incarnations, recover each target from its own `last + 1` (or, holding nothing, from the base of any holder of `L`, since the code picks one by answer order, taking that base as its trim) reading from an answer that covers the entry, fill a target whose next entry no answer covers by a jump from the source's base `T` (a recover run starting at `T` and carrying trim `T`, taken only on a sealed epoch, dropping what lies below; [ebs-quorum-wedge](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/specs/ebs-quorum-wedge/SPEC.md)), close by CAS (a loser takes the register's `L`), retry from a fresh seal.
- **Replay** of any entry up to `L` of a closed epoch from any replica whose incarnation matches. **Forget** is modelled by its result, not by the code's judgement: a closed epoch leaves the register only once every entry up to `L` is published, then each replica drops it and refuses it from then on. **Wipe:** a lost volume comes back empty with a new incarnation.

- **Degraded zones** ([ebs-zone-loss-writes](../../specs/ebs-zone-loss-writes/SPEC.md) Z6): the `zones` models add a third peer pair with both peers in az2, and the loss of az2 whole (`WipeZone`: `r2` and `r4` come back empty at once, counted as the one loss). The model lets any open choose that pair; the code takes it only when one other zone answers, so every code behaviour is a model behaviour.

A step is one replica decision or one register CAS, atomic as the replica's lock and the register's conditional write make them; a crash is a process that stops taking steps. Two simplifications: an open reads the incarnations inside its register write (the code reads them earlier, or a roll's prepared set up to `roll_after` old; a stale one only makes appends refused), and a recovery's read and recover are one step (two calls in the code; harmless with fixed bytes).

Not modelled: timeouts, backoffs and the unknown-append cap; the transport; journal fsync and torn journal frames (the replica's own crash tests cover those); in-epoch ensemble change (not built); the committer's, the open's and the reaper's decisions on what to forget, and the replica's register-floor forget rule; an open whose outcome was never seen, closed without a seal; D4 deposing; a takeover reading this node's live epoch with `read_live`; replay starting at `L`'s trim point (the model replays from 1, and treats an entry as published from the history, which TrimPublished ties to the replicas' trims); the S3 log; per-shard reading.

## Properties

| Name | Says |
|---|---|
| `Agreement` | two replicas never hold different bytes at one entry |
| `NoAckAboveL` | no acked entry lies above its epoch's closed `L` |
| `Durable` | an acked entry is published or on a replica of its fragment whose incarnation matches (one lost volume) |
| `PublishedRight` | what is published at an entry is what was acked there |
| `PublishedUnique` | one value per entry across everything published |
| `ForgetSafe` | a forgotten epoch lost no acked entry (with forget modelled by its result this follows from `NoAckAboveL`; it guards the model's own forget) |
| `TrimPublished` | an entry below a replica's trim is published (the takeover reads `Trimmed` as proof of publish) |
| `Replayable` | availability, not loss of acked data: every entry up to a closed `L` is published or served by a replica of the fragment, so the takeover can finish |
| `Sealable` | availability: an open epoch keeps two replicas of its fragment whose incarnations match, so it can be closed. Holds with peers in two zones and one zone lost; fails for a degraded epoch whose peer zone is lost (the known wedge, `zones-wedge`) |

## Running it

```bash
# tla2tools.jar of the 1.8.0 pre-release, TLC2 2026.12.06 rev ee917f6 (sha256 28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b)
docs/model/quorum-log/check.sh successors          # 1 writer, 2 successors at once
docs/model/quorum-log/check.sh restart             # 2 writer processes (restart in place, zombie), 1 successor
docs/model/quorum-log/check.sh gap                 # 1 epoch of 3 entries, narrowed actions (MCGap.tla): stops at the finding
docs/model/quorum-log/check.sh gap-safe            # the same model, every invariant but Replayable, to the end
docs/model/quorum-log/check.sh zones             # successors with the degraded pair and az2 lost whole
docs/model/quorum-log/check.sh zones-sealable    # three-zone pairs, az2 lost whole: Sealable too
docs/model/quorum-log/check.sh zones-wedge       # Sealable alone: stops at the known degraded wedge
docs/model/quorum-log/check.sh successors seal_one # a planted fault
```

Bounds: 4 replicas in 3 zones (own `r1` in az1, `r2` and `r4` in az2, `r3` in az3, so an open or a roll picks one of two peer sets), 2 epochs of 2 entries, 1 lost volume; symmetry over processes and over closers. The `gap` model narrows the actions (one peer set, no lost answers, retries, replays or forgets, only the own copy wiped) to reach a three-entry log. Every behaviour it has is one of the full model's, so a violation there is real; a clean run there says nothing about behaviours it leaves out.

## Results (2026-12-10)

Neither full model finishes in the sandbox: `successors` reached 47.4M distinct states (depth 17) and `restart` 31.5M (depth 16) with no violation before they were stopped. `gap-safe` completes (324,212 states). Figures and commands: [VERIFIED](../../specs/quorum-log-model/VERIFIED.md).

## Results (2026-12-14, degraded zones)

TLC2 2026.12.13 (rev 5b5eae3, the 1.8.0 pre-release jar of that day, sha256 a44d1d017b5f3c3c3e55434793e4ab35e740d08f3da2327b4733a184f90ed8b6), 4 workers, sandbox, each full run stopped after 20 minutes:

- `zones` with the safety invariants (every one but `Replayable` and `Sealable`): no violation in 28.6M distinct states (depth 16; the 2026-12-10 `successors` run reached 47.4M at depth 17). `zones ack_own_only` still reports `Durable`, so a planted fault is seen with the zone loss on.
- `zones-sealable` (three-zone pairs, az2 lost whole, `Sealable` plus every invariant): no violation in 27.3M distinct states (depth 16).
- `zones-wedge`: `Sealable` violated after 4 steps, the known wedge: `Open(p1, 1, {r1, r2, r4})`, then `WipeZone({r2, r4})`.
- `zones` with `Replayable`: violated after 11 steps, the same wedge on a closed epoch, no acked entry lost. The writer appends entry 1 to `r2` and `r4` before its own copy (nothing acked); a successor seals `r2` and `r4`, `L` = 1, and closes; az2 is lost, and entry 1 is on no replica, so the takeover's replay waits for az2. With peers in two zones a close quorum always spans two zones, so one lost zone leaves a copy. This is the Z3 downside of ebs-zone-loss-writes: while an epoch is degraded, or closed degraded with entries up to `L` not yet published, losing its peer zone stops the takeover until that zone returns.
- `gap-safe` (unchanged actions): completes, 324,212 distinct states, depth 27.

## Planted faults

`Bug` names one; each must make TLC report a violation. Each removes one rule (with `seal_no_floor`, recovery's own "sealed epoch" check is waived too, so only the fence goes).

| Bug | Fault | Caught by |
|---|---|---|
| `own_skips_floor` | the writer's own copy ignores the seal floor (ADR 0901 Q2's reason for the own copy being a replica) | `NoAckAboveL` |
| `seal_no_floor` | a seal does not raise the floor | `NoAckAboveL` |
| `ack_own_only` | an ack on the own copy alone | `Durable` |
| `seal_one` | a seal quorum of 1 | `Replayable` |
| `min_L` | `L` = the lowest `last` answered | `NoAckAboveL` |
| `ignore_inc` | seal answers counted whatever their incarnation | `NoAckAboveL` |
| `no_recover` | close without recovery | `Replayable` |
| `trim_unpublished` | trim at the acked point instead of the published one | `TrimPublished` (and `Durable` when checked alone) |
| `forget_unpublished` | forget a closed epoch before it is published | `ForgetSafe` |
| `adopt_live` | a restarted process appends into its predecessor's open epoch | `Agreement`; checked alone at 1 epoch of 1 entry, `PublishedRight` and `PublishedUnique` |
| `skip_target` | the D2 skip the jump replaced (`gap` model) | `Replayable` |
| `jump_trim_L` | a jump from `L` instead of the source's base, past unpublished entries (`gap` model with `MAX_ORD=4`) | `TrimPublished` |

Rules with no fault: the open's "every earlier epoch closed" guard and a replica refusing a forgotten epoch.

## Finding: a one-copy close wedged the takeover after one more lost volume

Fixed in the model by the jump ([ebs-quorum-wedge](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/specs/ebs-quorum-wedge/SPEC.md)): `check.sh gap` now completes with no violation, and `check.sh gap skip_target` brings the trace back. Before the jump, `check.sh gap` reported `Replayable` violated after 20 steps (the known D2 gap, `closed_one_copy`), with no acked entry lost:

1. The writer appends entry 1 to `r1` (own), `r2` and the slower `r3`, then entry 2 to `r1` and `r2`; it acks 2 and publishes 1 and 2.
2. It appends 3 to `r1` with lac 2 and trim 3: `r1` holds only 3 (`last` 3, `trim` 3).
3. A successor seals `r1`: `last` 3, `lac` 2, `trim` 3.
4. `r1`'s volume is lost (new incarnation).
5. The successor seals `r3`: `last` 1. `L` = 3, confirmed entry 2.
6. `r3` needs entry 2: at or below the confirmed entry and covered by no answer (`r1`'s base is 3), so `r3` is skipped; `closed(3)` lands. Entry 3, never acked, was on `r1` alone and `r2` never got it.
7. Replay of `[trim, 3]` finds no replica serving entry 3 (`TakeoverError::Quorum`), and `L` never changes, so the takeover of the node's shards never finishes.

With the jump, step 6 fills `r3` from `r1`'s base 3 instead, which needs a read from `r1`: after step 4 the read fails (new incarnation), the close cannot land, and a fresh seal counts `r2` instead (the `gap` model has no retries, so there the close never lands; the full models retry); with the volume lost after the close, `r3` holds entry 3.

Before the jump, losing the volume after the close instead ended the same way: entry 3 was on `r1` alone either way.
