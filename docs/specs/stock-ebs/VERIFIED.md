# `ebs` indices on stock members: verified

## Slice 1

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- stock::config stock::data_plane::bucket boot::formation` (29 pass). Each new test of the first version was seen red with the change it pins turned off (the `+stock` check, the implied switches, the `search` role, the fleet read); the GET count of AC-1 read 3 with the record's settle turned off, 4 with it.

- AC-1: `a_stock_members_bucket_is_recorded_and_refused_to_serverless_nodes_and_back` (crates/node/src/boot/formation_tests.rs), `a_later_members_open_reads_the_record_once_and_writes_it_never` and `a_bucket_enrols_the_members_lease_and_writes_only_its_registers` (crates/node/src/stock/data_plane/bucket_tests.rs, three objects then; four since slice 4) pass.
- AC-2: `a_member_serving_ebs_with_a_copy_directory_runs_the_quorum_log_and_holds_copies` and `what_a_member_does_not_run_is_refused_by_name` (crates/node/src/stock/config_tests.rs) pass.
- AC-3: `an_ebs_members_lease_names_its_zone_search_and_the_quorum_writer` passes.
- AC-4: `a_members_lease_tick_reads_the_fleet_once_a_period` passes.
- AC-5: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` and `cargo clippy -p oss-node --lib -- -D warnings` are clean; `cargo test -p oss-node --all-features --lib -- stock boot::` passes (699).

## Slice 2

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- stock::data_plane::bucket stock::data_plane::signed stock::tests`.

- AC-6: `a_members_replica_answers_signed_writers_and_refuses_others` and `a_member_without_the_quorum_log_adds_nothing` (crates/node/src/stock/data_plane/signed_tests.rs) pass; the first was seen red with the identity set to the stock random node id. Both refusals are matched on `FORBIDDEN`, the signature check's answer.
- AC-7: `each_renewal_reports_whether_the_replica_takes_appends` (crates/node/src/stock/data_plane/bucket_tests.rs) passes; seen red with the renewal not reporting the replica.
- AC-8: `an_ebs_members_replica_answers_on_its_transport_and_reopens_after_a_stop` (crates/node/src/stock/ebs_member_tests.rs) passes; seen red with the member dropping its replica at start.
- AC-5 (slice 2): `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` is clean; `cargo test -p oss-node --all-features --lib -- stock boot::` passes (703 before the review fixes; `-- stock:: boot::` 671 after).

## Slice 3

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib` filtered to the named tests, and `cargo test -p oss-cluster --test leases`.

- AC-9: `an_ebs_primary_acknowledges_on_the_quorum_log_and_a_promoted_member_reads_every_write` (crates/node/src/stock/data_plane/writers_ebs_tests.rs) passes; seen red with the holder not started (the open is refused: no keeper), and, before the head store's change, with the promotion refused (`is owned by node [member-1]`) for the claim's lifetime.
- AC-10: `a_member_running_the_quorum_log_refuses_ebs_only_when_awareness_names_another_attribute` (crates/node/src/stock/data_plane/zones_tests.rs) passes; seen red with the check inverted.
- AC-11: `a_member_whose_copy_disk_is_lost_names_no_search_role_at_its_next_renewal` (crates/node/src/stock/data_plane/bucket_tests.rs) passes; seen red with the renewal not looking at the disk mark.
- AC-12: `an_unnamed_take_declines_a_revoked_owners_head_for_the_named_take` (crates/cluster/tests/it/leases/unnamed_heads.rs) passes; seen red before the change. The other 248 tests of that binary pass.
- Serverless ebs takeover suites after the head-store change: `cargo test -p oss-node --all-features --test ebs_takeover_boot --test ebs_quorum_writer_boot --test ebs_zone_loss_boot --test ebs_quorum_roll_boot --test takeover_budgets` pass (3, 4, 4, 1, 1).
- AC-6 (slice 3): `a_members_replica_answers_signed_writers_and_refuses_others` checks the peer reads' and confirmations' lanes and handlers too.

## Slice 4

2026-12-26, on the branch of its PR, against `python3 scripts/stock-rig/rig.py up --nodes 3` (OpenSearch 3.10.0) and `target/debug/oss-node` built with `--all-features`.

- AC-13: `a_member_knows_the_fleet_from_its_open` (crates/node/src/stock/data_plane/bucket_tests.rs) passes; seen red before the open read the fleet. `a_bucket_enrols_the_members_lease_and_writes_only_its_registers` counts the digest as the open's fourth object, and `a_later_members_open_reads_the_record_once_and_writes_it_never` counts the second open's 8 GETs (4 of them the fleet read: index, digest, both leases) and 3 PUTs (lease, index, digest).
- AC-14: `docs/specs/stock-ebs/rig_ebs.py` printed PASS: 600 acknowledged writes, none lost, counts 200, 400, 400, 500, 600 through a Java node. The writer was killed with its last 100 writes acknowledged and unpublished (count 200 of 300); the next member held the primary 0.5 s after each kill and took writes in 1.0 s and 1.1 s; the second kill promoted the member restarted a minute before; after the holder's kill writes took 0.1 s. Members started together refused writes for 20.3 s after the index went green (the gap the spec names). A second run on the final commit passed the same way (promotions 0.5 s, writes 1.0 s and 1.1 s after, the restarted member promoted again), its first writes refused for 0.0 s. With the slice 2 build (`2ab2ad4`) it failed: `ebs-rig not green`, the primary `ALLOCATION_FAILED` after 5 attempts. Before the fleet read at open, an earlier version of the rig (a graceful stop, then the restarted member promoted 0.7 s after its start) logged `a commit cannot find enough holders` with `live: 1` and refused every write. Provisional: loopback, fs store.
- `docs/specs/stock-shard-lifecycle/rig_lifecycle.py` printed PASS, its `ebs` step seeing the primary started on the remaining member and its write answered 400 (reason "an exception is malformed").


## Slice 5

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib` filtered to the named tests, and the stock 3.10.0 rig (`scripts/stock-rig/rig.py up --nodes 3`).

- AC-15: `a_member_closing_its_ebs_writer_before_its_transport_leaves_the_next_one_every_write` (crates/node/src/stock/data_plane/writers_ebs_tests.rs) passes; seen red with the close and the transport's stop swapped (the old member order): the promotion failed `cannot keep its commit from the nodes holding it: NoPeerCopy`.
- AC-16: `a_members_lease_tick_reads_the_fleet_once_the_state_lists_a_member_it_does_not_know` (crates/node/src/stock/data_plane/bucket_tests.rs) passes; seen red with the tick not looking at the state's members, and, for a member started again within its earlier lease's lifetime, seen red with the earlier process's copy kept (the code review's finding).
- AC-17: `docs/specs/stock-ebs/rig_ebs.py` printed PASS: 800 acknowledged writes, none lost; the writer stopped by SIGTERM with its last 100 writes unpublished (its own copy counted 500 of 600) exited in 0.1 s, the next member held the primary and took writes at once (0.0 s), and every write was counted (700); the stopped member started again and held a copy. On the slice 4 build the same stop failed: the next primary's open failed `NoPeerCopy` and the head was then held by it (`is owned by node`), writes refused past 60 s. Before AC-16, a writer killed two seconds after a peer's restart failed the 15 s bound (`the write could not be made durable`). It passed again on the final commit, after the review fixes (the stopped writer again 0.1 s with 100 unpublished writes, 800 writes counted). Provisional: loopback, fs store.

## Slice 6

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib` filtered to the named tests, and the stock 3.10.0 rig (`scripts/stock-rig/rig.py up --nodes 3`).

- AC-18: `a_writer_unavailable_for_its_zones_fails_the_item_as_unavailable_shards` (crates/node/src/stock/shard_actions/write_tests.rs) passes; seen red before the change (the item's exception `Jdk(6)`, `IllegalArgumentException`). `an_ebs_write_with_too_few_zones_up_is_refused_as_unavailable` (crates/node/src/stock/data_plane/writers_ebs_tests.rs) passes: two members in two zones, the writer's refusal ends with the unavailable mark. `docs/specs/stock-ebs/rig_ebs.py` printed PASS: with the writer left alone, 10 writes through a Java node were answered 503 unavailable_shards_exception in 2.1 s ("the write could not be made durable, its outcome is unknown: the quorum log did not ack the write"); every member started again, the 10 ids sent again and 100 more writes acknowledged, all 910 acknowledged writes found and counted. A first run without resending those ids counted 910, not 900: refused writes of unknown outcome were found. A second run, in which the earlier writer kill was not followed by a restart, stopped the writer of the only zone left with members in it besides two, and writes after the stop were refused 503 for 15 s (`waiting before opening a quorum log epoch again`), as they should: the rig now restarts that member before the stop. The other steps passed as in slice 5 (promotions 0.5 s, SIGTERM stop 0.1 s with 100 unpublished writes). Provisional: loopback, fs store.
- AC-19: `a_stop_closes_as_many_copies_at_once_as_the_engine_allows`, `a_stop_starts_no_close_past_its_deadline_and_leaves_those_copies_held`, `a_close_that_panics_does_not_stop_the_others` and `no_more_closes_run_at_once_than_the_ceiling_and_none_with_nothing_held` (crates/node/src/stock/data_plane/stop_tests.rs) pass; the first two seen red with closes one at a time and no deadline (the old behaviour): peak 1, not 8; 10 closed, not 3. `a_deadline_set_before_the_plane_wakes_bounds_the_planes_closes` passes; seen red with the slot closed before the deadline was set (the first wiring, the code review's finding): 6 of 6 closed. `an_ebs_write_with_too_few_zones_up_is_refused_as_unavailable` also checks an ebs member's writers allow at least 8 closes at once.
- `cargo test -p oss-node --all-features --lib -- stock:: writer::`: 488 passed. `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` and `--lib` (default features) clean; `scripts/tree-checks.sh` exit 0.

## AC-20

2026-12-26, on the branch of its PR.

- AC-20: `a_writer_lost_after_a_publish_its_holders_could_not_read_leaves_the_next_one_every_write` (crates/node/src/stock/data_plane/writers_ebs_tests.rs, `cargo test -p oss-node --features stock,coordinator --lib`) passes in 3.5 s: member-3 promoted after member-2's transport stopped before its close reads a to d, publishes and writes on, and member-4 promoted after it reads a to f. Seen red with the taken keep back at the manifest's term: `[logs][0] cannot keep its commit from the nodes holding it: NoPeerCopy`, the error the coordinator's repro patch showed.
- `a_writer_lost_while_its_holders_copy_from_it_leaves_a_successor_that_takes_the_shard` (crates/node/tests/ebs_takeover_mid_copy_boot.rs, `--features writer,coordinator`) passes, three runs, 65 s each: five serverless nodes, a copy on each, the writer crashed once it had asked all four holders for its next commit and none had kept it; the successor takes the shard and all 2,002 acknowledged documents count. Seen red twice with the keep at the manifest's term: the successor's writes answered 503 `cannot keep its commit from the nodes holding it: NoPeerCopy` for 90 s.
- `copy_gate::tests::taken::the_live_predecessor_is_asked_first_then_the_ranked_nodes_never_this_one` checks the keep is asked at the taker's term as a claim, and `a_standbys_keep_names_the_holder_first_asks_in_the_bulk_class_and_counts_apart` that a hand-over's standby stays at the manifest's term.
- `a_takes_claim_set_needs_only_the_commit_beside_a_deposed_writers_unfinished_set` (crates/node/src/local_copy/tests/peer_copy.rs) and `a_successors_claim_set_holds_only_the_commit_beside_a_deposed_writers_unfinished_set` (crates/cluster/tests/it/pins_claim.rs) pin what the holder and its pins do at the two keys; they pass on the old code too, since the fault was the key the gate chose.
- Also passing: the `copy_gate`, `local_copy`, `copy_confirm`, stock `data_plane` and `writer::opener` unit tests (458), `cargo test -p oss-cluster`, and the booted suites `ebs_takeover_boot`, `ebs_accept_boot`, `ebs_quorum_writer_boot`, `ebs_repair_disks_boot`, `ebs_copy_confirm_boot` (22 tests). Provisional: loopback, fs store and emulator.
