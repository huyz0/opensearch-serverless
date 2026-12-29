# Composition spine: verified

Slice 1, 2026-12-24, on the branch of PR 2130.

- AC-1: `the_caps_follow_the_record_and_the_settings_alone` and `the_mode_or_the_format_says_an_index_is_on_node_disks` in crates/format/src/storage_mode.rs.
- AC-2: `scripts/check-mode-branches.py` passes on the tree; its planted cases in `scripts/selftest-checks.py` fail as they should (`scripts/tree-checks.sh` green).
- AC-3: `cargo test --all-features --no-fail-fast` over oss-format, oss-meta, oss-reader, oss-replication and oss-node: 8,844 passed, 1 failed. The failure, `what_is_not_served_is_refused` in crates/node/tests/it/script_fields.rs, comes from test order, not from this change: run alone it passes. Under `cargo test` it shares a process with crates/node/tests/it/ltr_rescore.rs, which turns the global Painless switch on and leaves it on. CI's nextest runs each test in its own process. No assertion was edited. Slice 2: the same command over oss-format, oss-writer and oss-node: 7,268 passed, 1 failed, the same test-order failure.
- AC-4: `scripts/check-budgets.py` passes, and `git diff --stat origin/main -- docs/request-budgets.md` is empty.
- AC-5: `git diff --stat origin/main` names none of crates/node/tests/it/cluster_state.rs, crates/node/tests/it/cluster_routes.rs and crates/node/tests/it/nodes_routes.rs, and their tests (`the_metrics_that_hold_no_index_are_answered_without_a_request`, `nodes_info_answers_each_live_node_with_no_store_request`) pass in the AC-3 run.

Slice 2, 2026-12-24, on the branch of its PR.

- AC-6: `cargo check --workspace --all-targets --all-features` compiles with the two renamed fields in crates/writer/src/bulk/info.rs; neither old flag is left on it.
