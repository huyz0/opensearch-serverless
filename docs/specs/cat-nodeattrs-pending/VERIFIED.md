# Verified: `_cat/nodeattrs` and pending tasks

Run on 2026-12-03 in a Linux sandbox:
- `cargo test -p oss-node --all-features --test cat_nodeattrs_pending`: 3 passed. The tests were seen red first, with no route ("no handler found").
- `cargo test -p oss-node --all-features --lib security_authz`: passed. The rule test was seen red first, without its rows.

- AC-1: `nodeattrs_draws_each_live_nodes_zone_with_no_store_request` in crates/node/tests/it/cat_nodeattrs_pending.rs
- AC-2: `nodeattrs_answers_by_alias` in crates/node/tests/it/cat_nodeattrs_pending.rs
- AC-3: `pending_tasks_answer_an_empty_queue` in crates/node/tests/it/cat_nodeattrs_pending.rs
- AC-4: `nodeattrs_and_pending_tasks_are_cluster_monitor_actions` in crates/node/src/security_authz/tests.rs
