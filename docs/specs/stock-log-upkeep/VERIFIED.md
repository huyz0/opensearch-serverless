# Verified: settling the write-log epochs a member's earlier process left

- AC-1: `a_forgotten_inherited_epoch_is_left_out_of_every_later_lease` (`cargo test -p oss-writer --test it node_log_keeper`: 9 passed), seen red with the forget keeping every epoch.
- AC-2: `a_commit_past_the_log_settles_it_whatever_the_state_says`, `an_index_with_no_descriptor_and_no_proof_of_deletion_keeps_the_log`, `a_head_an_earlier_process_holds_waits_even_for_a_deleted_index`, `a_head_this_process_or_another_node_holds_is_judged_by_proof`, `a_log_holding_nothing_of_a_shard_or_naming_no_index_is_judged_so` (`cargo test -p oss-janitor --test node_log inherited`: 5 passed), seen red with the deletion proof, the head check and the checkpoint comparison each changed.
- AC-3: `published_epochs_leave_the_lease_then_their_slots_go` (`cargo test -p oss-node --all-features --lib -- log_upkeep`: 5 passed), seen red with the slots deleted before a lease landed.
- AC-4: `an_unpublished_write_keeps_the_epochs_until_taken_and_published`.
- AC-5: `a_judgment_that_keeps_them_waits_and_a_shut_gate_reads_nothing` and `a_member_that_inherited_nothing_reads_nothing`, seen red with the gate and with the wait each removed.
- AC-6: PASS, `python3 docs/specs/stock-log-upkeep/rig_upkeep.py` (rig up --nodes 3, two members, three restarts with writes): leases named `[1]`, `[1, 2]`, `[1, 2, 3]` after the restarts, at most the emptied highest (`[1]`, `[3]`) 60 s after the last, the same after an idle restart, and the index counted 400.
- AC-7: `published_epochs_leave_the_lease_then_their_slots_go` (the emptied epoch, the deleted range and the slot past it) and `a_later_process_numbers_its_epochs_above_every_earlier_one`, seen red with no emptied epoch kept and with the emptied epoch judged again.
