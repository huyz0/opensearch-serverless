# Verified: repair of a lost holder

- AC-1: `clear_keeps_a_chunk_a_process_that_claimed_after_the_owner_went_took_over` and `clear_deletes_an_older_processs_chunk_while_nobody_claims` in crates/cluster/tests/holdings/fencing.rs, with the ebs-holdings clear tests still passing. Seen red, planted and restored: deleting any repaired chunk fails the first; deleting only the lost process's chunks fails the second.
- AC-2: `a_refresh_names_every_dead_lease_until_it_is_pruned_with_no_extra_read` in crates/cluster/tests/leases/dead_leases.rs.
- AC-3: `entries_round_trip_in_node_order` and `a_malformed_register_or_entry_set_is_refused` in crates/format/tests/holdings_pending.rs; `deaths_are_added_once_replaced_by_a_later_one_and_removed_by_process` and `a_racing_write_is_kept_and_a_full_register_waits` in crates/cluster/tests/holdings/pending.rs.
- AC-4: NOT-RUN: the winner is built in 4c; the owner probe is `the_owner_probe_names_the_process_that_owns_the_record` in crates/cluster/tests/holdings/pending.rs.
- AC-5: NOT-RUN: built in 4c.
- AC-6: NOT-RUN: built in 4c.
- AC-7: NOT-RUN: built in 4c.
