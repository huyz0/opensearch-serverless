# Quorum write log: a one-copy close must not wedge the takeover

Status: decided on 2026-12-10 after two design reviews, both for option A with B as the only fallback (no tie-break). See Decision.

## Problem

The TLA+ model of the quorum log (branch `claude/project-thread-x3a1xy`, `docs/model/quorum-log`, `check.sh gap`) found a trace in which no acked entry is lost but a closed epoch can never be replayed:

1. The writer appends entries 1 and 2 to its own replica `r1` and to `r2`, entry 1 also to the slower `r3`; it acks 2 and publishes 1 and 2.
2. It appends 3 to `r1` alone, with lac 2 and trim 3, so `r1` keeps only entry 3.
3. A successor seals `r1` (`last` 3, `lac` 2, `trim` 3); `r1`'s volume is then lost (new incarnation); the successor seals `r3` (`last` 1). `L` = 3, the confirmed entry is 2.
4. Recovery (crates/writer/src/log/quorum/close/recover.rs) must fill `r3` from entry 2. No answer covers it (`r1` keeps from 3), and 2 is at or below the confirmed entry, so `r3` is skipped (D2 in docs/specs/ebs-quorum-takeover). The close lands `closed(3)` with `one_copy` set.
5. A replay of `[trim, 3]` finds no replica with a matching incarnation serving entry 3 (`TakeoverError::Quorum`). `L` is fixed in the register, so the takeover of the node's shards never finishes.

Entry 3 was never acked: an ack needs the own copy and one peer, and neither peer holds it.

## Options

- **A. Bring a skipped target up to `L` by a jump.** A replica accepts a recovered run that starts above its last entry, when the run's `trim` covers the gap (entries below it are published), dropping what it holds below the trim. Recovery then always fills both answered replicas to `L`, so `closed(L)` means every entry in `(base, L]` is on two replicas. If the holder of `L` is lost between the seal and the read, the read fails and the close retries from a fresh seal, which no longer counts the lost replica (new incarnation) and settles a lower `L`. Costs: a replica and wire contract change (decide.rs `put` refuses a gap today; journal state of an epoch whose start moves), older replicas refuse the jump (fall back: today's skip), recovery of a target that held nothing already starts at the holder's base.
- **B. Refuse a one-copy close.** When recovery leaves fewer than two holders of `L`, fail the close and retry from a fresh seal. No protocol change, but no progress while a target cannot be extended and the third replica does not answer: the node's quorum shards stay unwritable, as with no seal quorum.
- **C. End the replay at an entry two replicas lack.** In the takeover (crates/writer/src/log/takeover/quorum.rs, quorum/scan.rs), an entry above the confirmed one that two replicas of the fragment answer they lack (matching incarnation, or a new incarnation, which holds nothing of the epoch) cannot have been acked, nor can any after it (acks are a contiguous prefix): the replay ends before it, as if `L` were one lower. No protocol change; the replay needs answers from two replicas, so a takeover with only one replica up still waits. The register keeps the higher `L`; every later reader must make the same judgement.

## Decision

**A, the jump; B's behaviour only when a target refuses it; the skip and the one-copy close are removed.**

- **C is unsafe as written** (both reviews): a wiped volume (new incarnation) proves nothing. If entry e was acked on `r1` and `r2` with the lac not yet past it, a close sealing `r1` and `r3` skips `r3`; after `r1` is wiped and `r2` is briefly unreachable, "`r1` and `r3` lack e" would drop an acked entry. Only the own copy at a matching incarnation, or both peers at matching incarnations, prove e was never acked. C also cannot start (the fence scan derives runs from `L`'s header, `scan::derive`), readers can disagree (a delayed `recover_run` can still land e) and the register keeps the higher `L`, so the forget judgement never sees it published.
- **B can wedge for good** (review A): with `r2`'s volume lost while `r3` lags past `r1`'s trim, every fresh seal returns the same answers and the close is refused although both survivors answer.
- **A is safe**: `L` stays the highest `last` of the seal quorum (`NoAckAboveL` unchanged). A target whose next entry no answer covers is sent a recover run starting at the source's trim `T`, carrying `trim: T`; the replica accepts a recover whose first entry is above its `last + 1` only on a sealed epoch with `first == trim`, raises its trim to the larger of its own and `T`, drops what it holds below and holds the run. Entries below a trim the writer sent are published (`TrimPublished`), and a read below `T` answers `Trimmed`, which the takeover already reads as published. So a landed `closed(L)` means two replicas at matching incarnations held every unpublished entry up to `L`. A holder of `L` wiped before the read fails the read (the read names its incarnation), the close fails (D1) and the fresh seal no longer counts it.
- The empty-target path sends the holder's base as `trim` (not only as `start`), so reads below it answer `Trimmed`, not `Lacks`.
- A refused jump (an older replica's `Gap`, `Full`, `Trimmed` because another closer jumped first) fails the close and writes nothing to the register; the close retries from a fresh seal. `ebs` still answers 501, so no older replicas are deployed.
- The trim raise and the hold are one journal record; compaction and restart keep the new trim.
- Edge: closer X jumps `r3` to trim 3, then closer Y's `closed(2)` wins the CAS; entry `L` = 2 then reads `Trimmed` on `r3`, and the takeover's read of `L`'s header must take `Published{below > L}` as "the epoch is published".

## Acceptance criteria

- AC-1: Replica: a recover run above `last + 1` is accepted only on a sealed epoch with `first == trim`; afterwards a seal answers `last` `L` and `trim` `T`, and a read below `T` answers `Trimmed`; refused when not sealed or `first != trim` (unit tests in crates/quorum-log).
- AC-2: Replica: a restart (journal replay) and a compaction keep the jumped trim and entries; a torn jump record leaves the epoch as before the jump (crash tests).
- AC-3: Close: a target no answer covers is filled by a jump from the source's trim; `Closed.one_copy` and the D2 skip are gone; a landed close has two answered holders of `L`; a refused jump fails the close with no register write (writer tests).
- AC-4: The gap trace replayed in a writer integration test: with `r1` wiped after the close the takeover finishes, reading entry 3 from `r3`; with `r1` wiped before the read the close fails and a fresh seal with `r2` closes at 2, and the takeover finishes.
- AC-5: Two closers, one jumping and one filling entry by entry, end at one `L` with identical bytes on every replica; a replay of `[trim, L]` succeeds with exactly one holder reachable; `L` reading `Trimmed` is taken as published.
- AC-6: The model encodes the jump (no skip; a read or recover from a wiped replica fails that step): `check.sh gap` finishes with no violation, `gap-safe` and every planted fault unchanged, new faults `skip_target` (caught by `Replayable`) and `jump_trim_L` (caught by `TrimPublished`); `successors` and `restart` run as bounded runs to today's depth with no violation.

## As built

- The jump goes to the trim of an answered holder of `L` whose run starts at its trim (`start <= trim`); a holder whose run starts above its trim (a seeded replacement) proves nothing about the entries between and gives no jump: the close fails. A replica filled empty now carries the holder's trim, so it qualifies; none filled by the older empty-target path are deployed (`ebs` answers 501).
- A replica raising its trim frees the slots below it before placing the entry, so a jump over a long gap costs no slot per skipped entry.
- `Closed.jumped` counts replicas holding part of the epoch that jumped; a replica holding nothing of it also starts at the trim and is not counted.
- AC-6 is done on the model branch (commit f97d467b).

