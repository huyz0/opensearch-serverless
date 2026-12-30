# Verified: a primary's replica phases tried again

- AC-1: `crates/node/src/stock/stock_shards/replica_retry_tests.rs` `load_and_connect_failures_are_tried_again_and_nothing_else_is`.
- AC-2: `the_cluster_s_retry_settings_are_read_a_transient_one_first`.
- AC-3: `a_delay_is_random_up_to_its_bound`.
- AC-4: `a_replica_refusing_for_load_takes_the_bulk_once_it_can`.
- AC-5: `a_replica_refusing_past_the_retry_timeout_is_failed`.
- AC-6: `where_a_copy_stands_for_its_primary`, `a_copy_that_leaves_the_group_mid_retry_is_cut_short_and_not_counted`, `a_primary_that_closes_mid_retry_fails_the_operation_and_no_copy`, `a_primary_that_closes_before_its_replica_phase_fails_the_write` (fails on the code before the fix, which answered the write as one copy written).
- AC-8: `a_delay_bound_doubles_up_to_its_cap`.
- AC-7: `docs/specs/stock-replica-retry/rig_retry.py`, run on 2026-12-30 as root against the 3.10.0 min rig (`rig.py up --nodes 2`) with a debug member, after the review fixes, printed `PASS replica-retry: 4 s of reset connections to stock-0 under writes; its copy stayed in sync as {'iLl5RyiWQe-WhvU5EilU7g', 'PzIgGRLfTSGHIEFM6n2QDA'}, both copies count 6000`. With the member built before this change it printed `FAIL replica-retry: no copy on 'stock-0': the replica was failed, copies [('rust-rig-1', True, 'STARTED'), (None, False, 'UNASSIGNED')]`. An earlier version of the script cut the manager's node when the manager had moved to `stock-1`; the member then lost its leader and its primary was failed, so the script now picks the Java node that is not the manager. `docs/specs/stock-recovery-source/rig_replicas.py --only relocate-off` also passed after the change.
- Reviews: two independent code reviews, both "merge after fixes". Fixed: a primary that closes while a phase is tried again fails the operation as `RetryOnPrimaryException` and fails no copy; a copy that left the group is answered `IndexShardClosedException` and not counted; the cancel is checked again after each delay; a garbled frame is not tried again, a wrong peer or version at the handshake is; the bound doubling is a tested function; the head-of-line holding of lane threads is in Risks.
