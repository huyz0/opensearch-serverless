# Verified: a renewal whose answer was lost does not fence a live node

Tests run in the cloud sandbox.

- AC-1: `a_renewal_whose_answer_was_lost_does_not_mark_the_node_to_let_go` in crates/cluster/tests/it/leases/nudge.rs; seen failing with the own-copy check always false.
- AC-2: `a_register_moved_by_another_process_or_a_revoke_still_marks_the_node`, `a_live_copy_of_another_process_or_an_expired_own_copy_still_marks_the_node` and `a_lost_renewal_then_a_lapse_still_marks_the_node` in crates/cluster/tests/it/leases/nudge.rs (seen failing with the check always true); `a_listed_lease_that_is_gone_is_pruned_and_a_renewal_re_enrols` in crates/cluster/tests/it/leases/refresh.rs.
