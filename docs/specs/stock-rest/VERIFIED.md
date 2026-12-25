# Verified: stock REST

Step 1 (local reads) is built; step 2 (forwarding and create) follows. A criterion is unproven until its evidence is written here.

- AC-1: NOT-RUN: step 2.
- AC-2: NOT-RUN: step 2. Until then a forwarded route answers a named 503 (`rest::listen::tests::a_listener_refuses_what_it_does_not_forward_by_name`).
- AC-3: NOT-RUN: step 2.
- AC-4: NOT-RUN: step 2. Step 1 makes no object-store request: the listener and the reads use only the applied state in memory.
- AC-5: NOT-RUN: step 2.
- AC-6: NOT-RUN: step 2.
- AC-7: NOT-RUN: step 2.
- AC-8: PASS (rig, 2026-12-25, `rig_health_1000.py`, 3-node 3.10.0 min rig): over 1,000 publications (one `refresh_interval` update each), `_cluster/health?local=true` on the member was byte-equal to a Java non-manager's `local=true` answer at the same state version 1,000 times, and equal to the manager's `_cluster/health` after dropping `number_of_pending_tasks`, `number_of_in_flight_fetch` and `task_max_waiting_in_queue_millis` 1,000 times. These publications leave health green; status changes are covered by AC-9's rig runs. Unit tests: `rest::health::compute::tests::*`, `rest::tests::*` (waits, timeouts, the wait bound, refusals, Java's error texts).
- AC-9: PARTIAL (2026-12-25).
  - Fixture: `rest::state::tests::every_case_renders_as_java_renders_it_or_is_refused_for_a_failure`: of 132 cases (every recorded three-node state with the seven rendered metrics, plus metric subsets and index filters on four states) rendered by Java 3.10.0's own classes (`crates/node/src/stock/rest/state/fixtures/StateRender.java`), 107 are byte-equal and 25, whose routing carries a failed shard, are refused by name, as SPEC.md states. `rest::java_order::tests::grown_tables_iterate_as_javas_hash_map` pins key order against Java for 13, 30 and 100 keys.
  - Rig (`rig_check.py`): across creates, replica changes, close and open, unassignable replicas, a write block, an exclusion that relocates shards, and a delete, `_cluster/state/<all seven>?local=true` was byte-equal to a Java non-manager's at the same version in 61 of 61 checks (0 skipped), and `_cluster/health?local=true` at three levels and for named indices in 244 of 244.
  - Lost manager (`rig_lost_manager.py`): with the Java manager's process killed, the member's local health went yellow, then red with `discovered_cluster_manager:false`, then yellow under the new manager, the same sequence the surviving Java node answered. `no_manager::tests::a_lost_manager_reads_as_the_recorded_state_without_one` checks the state against the one Java recorded; `rest::view::tests::a_member_without_a_manager_answers_the_state_without_one` and `a_wait_ends_at_a_change_of_manager` check the reads take it until the followed manager's state is applied (rig re-run on the rebased build, 2026-12-25 20:55Z: the same three-step sequence as the Java node; rig_check again 244 health and 61/61 state bodies byte-equal).
  - Refusals: `_cluster/state?local=true`, `_all` and `metadata` name `[metadata]`, and no `local=true` request is forwarded (`rest::tests::a_local_cluster_state_with_metadata_is_refused_by_name_never_forwarded`, counting the forward).
  - NOT-RUN: the clause "with publications to the member held back, its version is behind the manager's".
- AC-10: NOT-RUN: step 2 (`_cat/nodes` is forwarded).
- AC-11: NOT-RUN: step 2. Until then the listener serves loopback only (`rest::listen::tests::no_http_address_means_no_listener`).
- AC-12: NOT-RUN: step 2.
- AC-13: PASS (2026-12-25): `python3 scripts/no-stock-tests.py` ran every oss-node gate without the stock feature ("no-stock-tests: ok, 120 gates and 4 whole targets without stock"); `scripts/tree-checks.sh` (with `check-mode-branches`) passes; no file outside `crates/node/src/stock/`, its port-map rows and this spec changed, so no serverless route changed.
