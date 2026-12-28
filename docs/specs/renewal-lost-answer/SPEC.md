# A renewal whose answer was lost does not fence a live node

## Serves

The goal that a live node keeps its lease and its shards through a short store fault (see [renewal-retry](../renewal-retry/SPEC.md) and [host-loss-writes](../host-loss-writes/SPEC.md)). Found by both reviews of the renewal retry (PR 2075).

## Change

A renewal swap that lands in the store but whose answer is lost (a timeout or a dropped connection after the write) leaves the node holding the old generation. The next renewal then conflicts, reads the register, swaps against what it read, and, because the register "moved underneath", used to set `revoked_seen`; the lease thread's fence then released every shard the live node held. The retry from PR 2075 makes that next renewal come within a tick, so a single lost answer fenced a healthy node.

`Membership::renew_once` now leaves `revoked_seen` alone when the register it read after the conflict holds this very process's own lease (same ephemeral id), unrevoked and unexpired at the renewal (`nudge::own_copy`). Every peer that takes a node's shards over first swaps the lease to a revoked copy at the generation it read (`oracle`/`peers` revoke, `dead`, `early_revoke`), or finds the register absent: a revoked copy is caught first by `revoked_underneath`, and an absent register, another process's lease (also one at the same address after a restart), an expired copy, or a lapse since this process's last answered renewal (`self_lapsed_at`, checked before the swap) still marks the node. So with its own live copy in place no peer can hold the shards. The mark is now set before the follow-up swap, so a lost answer on that swap (for example a create after the register was deleted) cannot drop it.

Not changed: a register holding another process's lease, a revoked copy, an absent register, or a lease that ran out; the node still re-enrols after any moved register (an index read and a forced index swap, as before).

## Acceptance criteria

- AC-1: a renewal of this process's that landed with its answer lost leaves the node's next renewal succeeding without marking it to let go of its shards.
- AC-2: a register moved by another process, or holding this process's revoked lease, still marks the node.

## Test plan

- AC-1: `a_renewal_whose_answer_was_lost_does_not_mark_the_node_to_let_go` in `crates/cluster/tests/it/leases/nudge.rs`.
- AC-2: `a_register_moved_by_another_process_or_a_revoke_still_marks_the_node`, `a_live_copy_of_another_process_or_an_expired_own_copy_still_marks_the_node` and `a_lost_renewal_then_a_lapse_still_marks_the_node` in the same file, and the existing `a_listed_lease_that_is_gone_is_pruned_and_a_renewal_re_enrols` in `refresh.rs`.

## S3 request budget

None added: the read after a conflict already happened; only what is done with it changes.

## Switch

None: a fix, with no downside measured or expected.

## Risks

- Two reviews, both "merge after fixes": tests did not pin the negative cases (added: a restart at the same address, an expired own copy, a lapse after a lost renewal); the mark could be dropped by a lost answer on the follow-up swap (moved before it); the spec's reasoning and enrol cost were corrected. The redundant `!revoked` clause is kept as defence in depth; `revoked_underneath` catches a revoked copy first. A renewal whose lost answer is a 412 on S3 (`Conflict(None)`) takes the same path inside one call; no fault-injecting store test covers it yet.

- The check trusts the ephemeral id as this process's alone, as the duplicate check already does.
- A lost answer on a renewal that changed the stamped lifetime leaves `stamped_millis` as before; the next renewal writes it again.
