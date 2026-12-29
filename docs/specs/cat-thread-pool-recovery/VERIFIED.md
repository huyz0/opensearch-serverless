# Verified: `_cat/thread_pool` and `_cat/recovery`

Run on 2026-12-03 in a Linux sandbox: `cargo test -p oss-node --all-features --test nodes_routes` (12 passed), the two new tests seen red with the routes not registered ("no handler found"); `cargo test -p oss-node --all-features --lib -- security_authz cat_node` (8 passed). After the code review, the column, alias and pool-type checks were tightened against `RestCatRecoveryAction`, `RestThreadPoolAction` and `ThreadPool.THREAD_POOL_TYPES`, seen red ("fixed" for `search`, no `translog_ops`), then green: `cargo test -p oss-node --all-features --test nodes_routes cat_` (3 passed).

- AC-1: `cat_thread_pool_draws_the_asking_nodes_pools_with_stock_columns` in crates/node/tests/it/nodes_routes.rs
- AC-2: `cat_thread_pool_draws_the_asking_nodes_pools_with_stock_columns` in crates/node/tests/it/nodes_routes.rs
- AC-3: `cat_recovery_answers_no_recoveries_with_stock_columns` in crates/node/tests/it/nodes_routes.rs
- AC-4: `the_discovery_routes_are_cluster_monitor_actions_and_multi_get_checks_its_body` in crates/node/src/security_authz/tests.rs
