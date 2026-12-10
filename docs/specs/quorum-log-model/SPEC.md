# Model check of the quorum write log

## Serves

ADR 0901's consequence: seal and recovery are consensus-adjacent and need a model check or deterministic simulation before `ebs` is accepted. Asked by the owner on 2026-12-10 ("did we do TLA+ here to prove" ... "y").

## Change

A TLA+ model of one writer node's quorum write log as built on `feature/ebs-mode`, its TLC runner and planted faults, in [docs/model/quorum-log](../../model/quorum-log/README.md). No product code changes. A trace TLC finds goes to the EBS thread before any code change.

The model covers ADR 0901's list, mapped:

| ADR 0901 case | In the model |
|---|---|
| zombie writer, one restarting in place | `restart`: two processes of the node, both appending; the second closes the first's epochs and opens the next |
| two successors at once | `successors`: two closers seal, recover and CAS the same epoch |
| successor crashing mid-recovery | a closer stops at any step; `Reset` retries from a fresh seal; another closer finishes |
| ensemble CAS racing a bump | as built there is no in-epoch ensemble change: a roll ends the epoch and the next open (one CAS, guarded by every earlier epoch closed) races closes and seals |
| wiped replica answering a seal | `Wipe` gives a new incarnation; its answers are not counted, its appends and recovers refused |
| deposed writer appending during a seal | appends and seals interleave per replica; the floor refuses appends after a seal |
| torn tail | not here: a torn journal frame is the replica's crash tests' (ADR 0901 slice 1). The model has the nearby case of an append that landed with its answer lost and was retried with identical bytes |
| trim racing recovery | trim rides appends at the publish point; recovery refuses below a target's trim and reads only what an answer covers |
| forget racing a close and a take | partly: forget is modelled by its result (a closed, fully published epoch leaves the register, then replicas drop it and refuse it), racing seals, closes and replays; the committer's, open's and reaper's decisions on what to forget and the replica's register-floor rule are not modelled |

Not modelled (full list in the README): in-epoch ensemble change (not built), timeouts, backoffs and the unknown-append cap, the transport, journal frames and compaction, the forget decisions, an unseen open closed without a seal, D4 deposing, `read_live`, the S3 log, and per-shard reading.

## Acceptance criteria

- AC-1: TLC checks the `successors` model (1 writer process, 2 successors, 4 replicas in 3 zones, 2 epochs of 2 entries, 1 lost volume) with no violation of Agreement, NoAckAboveL, Durable, PublishedRight, PublishedUnique, ForgetSafe, TrimPublished and Replayable, exhaustively or, if the state space is too large for the sandbox, to a stated number of distinct states.
- AC-2: TLC checks the `restart` model (2 writer processes, 1 successor) with no violation of the same invariants, at stated bounds, exhaustively or to a stated number of distinct states.
- AC-3: TLC checks the `gap-safe` model (1 epoch of 3 entries, narrowed actions) exhaustively with no violation of every invariant but Replayable, and the pre-jump close (`gap` before the jump, `gap skip_target` after it) reports Replayable violated: the known one-copy close (ebs-quorum-takeover D2), whose trace was sent to the EBS thread. A clean narrowed run says nothing about the behaviours it leaves out.
- AC-4: each of the 10 planted faults in the README makes TLC report a violation, and every invariant is caught by at least one fault: Agreement, NoAckAboveL, Durable, PublishedRight, PublishedUnique, ForgetSafe, TrimPublished and Replayable.

- AC-5: with the jump of [ebs-quorum-wedge](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/specs/ebs-quorum-wedge/SPEC.md) (that spec's AC-6) in place of the D2 skip, `gap` completes with no violation, `gap-safe` and the earlier faults are unchanged, `skip_target` is caught by Replayable and `jump_trim_L` by TrimPublished, and bounded `successors` and `restart` runs reach the earlier depths (17 and 16) with no violation.

## Test plan

AC-4 is the "seen it fail" check for AC-1 to AC-3: each fault removes one protocol rule (floor on the own copy, floor on seal, own copy in the write quorum, seal quorum of 2, `L` = highest, incarnation check, recovery, trim at publish, forget after publish, a new epoch a process) and must be caught. Rules with no fault are listed in the README.

## S3 request budget

Unchanged: no product code.

## Switch

None: a model and a script, not behaviour.

## Risks

- The model is not the code: a rule the code breaks but the model keeps is missed. The replica's decisions follow `crates/quorum-log/src/decide.rs` line by line; the closer follows close.rs and recover.rs as the takeover spec describes them.
- Small bounds: 2 epochs, 2 or 3 entries, 4 replicas, 1 lost volume. Bugs that need more are missed (small-scope hypothesis).
- Atomic steps: a replica decision and its fsync are one step; a replica that answers before fsync breaks Durable outside the model.
