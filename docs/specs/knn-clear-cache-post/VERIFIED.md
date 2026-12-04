# Verification

- Regression observed before the route fix: `cargo test --locked -p oss-node
  --all-features --test server knn_api::clear_cache_closes -- --nocapture`
  ran one test and failed because POST returned 405, allowing only GET.
- AC-1: `an_assembled_node_answers_the_stock_post_clear_cache_fixture` in
  crates/compat/tests/node_cluster/knn_admin.rs passed: all five selected stock
  steps (create, bulk, warmup, POST success and POST missing-index response).
- AC-2: `clear_cache_closes_the_open_shards_returns_the_charge_and_asks_for_nothing`
  in crates/node/tests/server/knn_api.rs passed after POST registration:
  zero warm requests, memory returned, next search reopened the shard.
- AC-3: `clear_cache_keeps_get_compatibility_and_a_cold_clear_reads_the_index`
  in crates/node/tests/server/knn_api.rs passed on the instrumented test binary:
  exactly 2 whole GETs, 10 ranged GETs, zero other operations for each method.
- AC-4: `clearing_knn_cache_requires_its_index_action_for_post_and_get` in
  crates/node/src/security_authz/tests.rs and
  `knn_cache_clear_checks_the_index_permission_for_post_and_get` in
  crates/node/tests/server/security_authz.rs passed (one unit and one HTTP test).
- AC-5: `without_the_routes_every_path_is_an_unknown_route` in
  crates/node/tests/server/knn_api.rs passed, including POST.

All HTTP tests use the in-process S3 emulator. The full local gate and hosted
CI are pending. Wildcard/alias expansion and full page-cache eviction are
outside the served contract.
