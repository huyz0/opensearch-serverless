# Verified: the lease digest twice a period in a large fleet

Tests run in the cloud sandbox.

- AC-1: `the_writer_is_due_a_sixth_of_a_lifetime_after_its_write_and_asking_costs_nothing`, `below_the_fleet_size_or_at_zero_the_digest_keeps_its_usual_pace` `the_writer_keeps_a_copy_until_its_owner_is_due_and_drops_a_dead_one_by_its_expiry` and `a_revocation_still_listed_shows_by_the_first_write_after_the_owner_is_due` in crates/cluster/tests/it/leases/digest_pace.rs.
- AC-2: `at_the_fast_pace_no_reader_reads_a_lease_and_the_writer_one_a_period` in crates/cluster/tests/it/leases/phase.rs.
- AC-3: `the_cluster_setting_sets_the_pace_and_a_bad_value_keeps_it` and `the_digest_writer_refreshes_between_periods_when_its_write_is_due_and_no_other_node_does` in crates/node/src/boot/renew_pace_tests.rs.
