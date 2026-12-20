# A copy confirm timeout that grows with the bytes a holder must copy

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), and the order decided after the [opt-in measurements](../ebs-opt-in/SPEC.md#what-the-measurements-say): first this timeout, then extent checksums, then holders copying from a same-zone peer.

## Where things stand

- A writer's gate waits for holders' answers until `started + min(budget, serverless.copies.confirm_timeout_millis)`. The setting defaults to 10 s and goes up to 60 s. The budget is what is left of the 5 minute swap deadline (`copy_gate.rs`, `ShardGate::confirm`).
- A holder copies what it is sent at its node's pace, `indices.replication.max_bytes_per_sec` (128 MiB/s by default; `-1` takes the recovery rate, and `0` there is unpaced), shared by its confirm workers and its peer copies (`local_copy.rs`). Today only the local copies read that key (`boot/follow.rs`); the gate does not.
- What a holder is sent depends on what the gate remembers of it (`copy_gate/plan.rs`). A holder that confirmed the last commit gets the new files only (`Over`). A new or replaced holder gets the whole list (`Whole`).
- Measured, provisional: a holder replacing a lost one copied 1.8 GiB in 14.3 s at the default pace. Under the default 10 s timeout the writer's call ends as `Refused` (`copy_gate/holder.rs`). The holder keeps copying: the deadline never reaches it (`copy_confirm.rs`). But the writer cools that holder for 5 s (`COOLDOWN`) and, after a 1 s backoff, asks a substitute with the whole list: a second full copy from the object store, which can time out the same way. So a timeout too short for the bytes costs GETs, not only latency. (Found by the reviews; the first draft said the retry confirmed through `Over(key)`, which is false: only a confirmed holder is remembered.)
- The drain's barrier (`ebs_drain::BARRIER`, 60 s) assumes no writer counts a confirmation more than 60 s after asking for it: the setting's cap.

## Options for review

- **O1, which bytes.**
  - (a) The commit's whole size, the same for every holder.
  - (b) The most bytes any holder asked in the round is sent (`Whole` or `Over` delta), one deadline for the round.
  - (c) Each holder's own deadline from the bytes it is sent. The round still waits for all its answers, but a holder sent a small delta that hangs times out on the base timeout.
- **O2, the rate.** `indices.replication.max_bytes_per_sec`, read from the register on each poll like the other gate settings. Unpaced (`0`): no extension, since no pace bounds the copy. The holder shares its pace with its other copies, so bytes / rate is the least the copy takes, not the most.
- **O3, the cap.**
  - (a) 60 s, the setting's own maximum, which keeps the drain's barrier true unchanged.
  - (b) A new setting for the cap, which the drain's barrier reads too.
- **O4, scope.** The writer's confirm only, or also the drain's `keep`, which asks under its own budget.
- **O5, formula.** `timeout + bytes / rate`, capped; or `max(timeout, bytes / rate)`.

## Decisions

Two independent reviews agreed on every option; no tie-break.
- **O1 (c), per holder.** `ask` already plans per holder, so it knows the bytes it sends. One holder's deadline is `min(round deadline + bytes / rate, hard deadline)`, where the round deadline is today's (`started + min(budget, timeout)`) and the hard deadline is `started + min(budget, CAP)`. The bytes are the holder's whole send, summed over its parts, and recomputed when `NeedWhole` turns a delta into the whole list. A round-2 substitute keeps round 1's deadlines: it never runs past the hard deadline. A holder sent a small delta that hangs is given up on near the round deadline even beside a holder sent the whole list.
- **The slot wait stays on the round deadline**, so a big copy does not hold other shards' gates on `Busy` longer than today's timeout; the call itself may hold its slot to its own deadline (Risks).
- **O2.** The rate is `Tuning::read(register).replication`, read with the other gate settings in `GateConfig::followed` on every poll, so `0` and `-1` resolve as the holder resolves them, and a value stock refuses reads as its default, as `Tuning::read` does. Unpaced: no extension; no pace bounds the copy, and that case keeps today's behaviour.
- **O3 (a).** `CAP` = 60 s, the setting's own maximum. The drain's barrier rises from 60 s to 75 s, so a writer's swap after its last counted confirmation has 15 s of room (a review's find; the gap existed at 60 s already). A compile-time assert holds `CAP + 15 s <= BARRIER`.
- **O4, both.** The drain's `keep` goes through the same code. Its base stays its own budget; its hard deadline is `started + CAP`.
- **O5.** `timeout + bytes / rate`, capped: the timeout pays for the round trip, the pin log fsync and the holdings write, and bytes / rate is only the least the copy takes, since the pace is shared. At the default pace the cap fits about 6.2 GiB.
- **Observe** waits the same way: one code path, bounded by the same cap. An observe publish may now wait up to 60 s on a big re-copy where it waited 10 s.

## As built

- `copy_gate/window.rs`: `CAP` (from `copies_setting::MAX_CONFIRM_TIMEOUT_MILLIS`, which the setting's bound now names) and `Window{round, hard, rate}`, with `for_files` summing a list's lengths.
- `GateConfig.rate`, read by `followed` through `Tuning::read`. Writers and the drain start at the default pace (`copy_tuning::DEFAULT_RECOVERY`) until the first register read.
- `ShardGate::confirm` and `keep` build one `Window` a commit; `decide_files` and `ask_all` carry it; `ask` works out each list's deadline, again for a whole list resent; `pass` waits for a slot until `min(round, deadline)`.
- `ebs_drain::BARRIER` 75 s and `SWAP_ROOM` 15 s, with a compile-time assert against `CAP`. [ebs-drain](../ebs-drain/SPEC.md) updated.

## Acceptance criteria

- AC-1: A holder sent `b` bytes at rate `r` is waited for until `round deadline + b / r`, never past `started + min(budget, CAP)`. Checked by a gate unit test whose link records the deadline it is given, at several sizes, both bounds.
- AC-2: Unpaced (rate 0): the deadline is the round deadline alone. Unit test.
- AC-3: In one round, a holder sent a small delta gets about the round deadline while a holder sent the whole list gets the extended one. Unit test.
- AC-4: A `NeedWhole` resend is given the whole list's deadline. Unit test.
- AC-5: The slot wait uses the round deadline: with every slot taken, a holder sent a big list answers `Busy` at the round deadline. Unit test.
- AC-6: Round-2 substitutes keep round 1's hard deadline. Unit test.
- AC-7: `CAP + 15 s <= BARRIER`, checked at compile time, and `CAP` equals the setting's maximum, checked by a unit test.
- AC-8: The rate follows the register: `GateConfig::followed` reads `indices.replication.max_bytes_per_sec` as `Tuning::read` does (`-1` takes the recovery rate). Unit test.
- AC-9: The drain's `keep` extends the same way, capped at `started + CAP`. Unit test.
- AC-10: A booted run where a new holder must copy more than `timeout × rate` bytes publishes on its first round under enforce, with `short`, `substitutes` and `resent_whole` at 0. Booted test with a small timeout and a slow pace.
- AC-11: The EBS booted suites still pass.

## S3 request budget

None added. The change moves when the writer stops waiting, not what anyone reads.

## Risks

- A longer wait holds the shard's publish longer when a holder is truly gone, and its call holds one of the 64 node-wide slots until its own deadline, up to 60 s where it was 10 s. The cap bounds it, and a dead holder's lease drops it from the next round.
- A list of more than one part takes a slot for each part. Once the round deadline has passed, a later part finding all 64 slots taken answers `Busy` though the holder's own deadline has not passed, and the parts it confirmed are asked again next time (found by a code review; accepted: only with every slot taken).
- `Whole` overstates what a holder copies when it already has some extents; that only lengthens the wait on a holder that is truly hung.
- The drain's own budget is still read once at start, not followed (outside this change).
- The writer's view of the rate can lag a holder's by one register poll.
