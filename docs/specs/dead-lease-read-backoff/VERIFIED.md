# Verified

Emulator, so any request number is provisional.

- AC-1: `without_a_policy_a_dead_lease_is_read_on_every_refresh` in crates/cluster/tests/it/leases/dead_hold.rs, and the existing lease tests, which run with no policy and pass unchanged
- AC-2: `a_node_that_cannot_reap_reads_a_dead_lease_once_per_interval_and_still_reports_it` in crates/cluster/tests/it/leases/dead_hold.rs (the meter shows exactly the dead lease's read saved)
- AC-3: `a_node_that_may_reap_reads_fresh_including_when_it_becomes_one_mid_interval` in crates/cluster/tests/it/leases/dead_hold.rs
- AC-4: `a_node_that_may_reap_reads_fresh_including_when_it_becomes_one_mid_interval` in crates/cluster/tests/it/leases/dead_hold.rs, where the policy is evaluated over the live view of the refresh in progress, so a node that becomes a reaper reads fresh in that refresh
- AC-5: `a_node_that_cannot_reap_reads_a_dead_lease_once_per_interval_and_still_reports_it` in crates/cluster/tests/it/leases/dead_hold.rs
- AC-6: `a_dead_node_that_renews_is_seen_live_after_its_interval` in crates/cluster/tests/it/leases/dead_hold.rs
- AC-7: `a_held_lease_whose_log_was_forgotten_is_dropped_when_next_read` in crates/cluster/tests/it/leases/dead_hold.rs
- AC-8: NOT-RUN: the provider-named and own-lease exemptions are in the loop condition of `refresh_naming`, with no test of their own
- AC-9: `a_snapshot_made_from_a_held_copy_carries_the_copys_age` in crates/cluster/tests/it/leases/dead_hold.rs; NOT-RUN for the peer-view adoption clearing held copies: no test
- AC-10: `a_lease_expiring_ahead_is_due_at_once` in crates/cluster/src/lease/dead_hold.rs
- AC-11: `a_node_may_reap_within_the_reaper_count_and_one_spare_rank_only` in crates/node/tests/it/proactive_second_reaper.rs

Not covered: gate.sh, coverage and mutation sweeps were not run locally; no measured saving on a fleet. The switch (`OSS_DEAD_LEASE_BACKOFF`) stays off until measured.
