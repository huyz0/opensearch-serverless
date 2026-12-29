# Verified: `_nodes/stats` and `_cluster/stats`

Run on 2026-12-03 in a Linux sandbox: `cargo test -p oss-node --all-features --test nodes_routes` (10 passed), the three new tests seen red before the routes existed (`/_nodes/stats` answered 501, `/_cluster/stats` had no route); `cargo test -p oss-node --all-features --lib proc_stats` (3 passed) and `--lib security_authz` (7 passed).

- AC-1: `node_stats_answer_the_asking_node_alone_with_every_section_and_no_store_request` in crates/node/tests/it/nodes_routes.rs
- AC-2: `node_stats_answer_the_asking_node_alone_with_every_section_and_no_store_request` in crates/node/tests/it/nodes_routes.rs
- AC-3: `node_stats_filter_by_metric_and_refuse_a_peer` in crates/node/tests/it/nodes_routes.rs
- AC-4: `node_stats_filter_by_metric_and_refuse_a_peer` and `the_nodes_apis_not_served_are_refused_not_read_as_a_node_name` in crates/node/tests/it/nodes_routes.rs
- AC-5: `cluster_stats_count_the_live_nodes_from_their_leases` in crates/node/tests/it/nodes_routes.rs
- AC-6: `the_discovery_routes_are_cluster_monitor_actions_and_multi_get_checks_its_body` in crates/node/src/security_authz/tests.rs
- AC-7: `the_search_pool_is_the_search_gates_counters_and_the_others_stay_zeros` in crates/node/src/nodes_stats/page_cache_tests.rs, and `each_proc_file_is_read_as_linux_writes_it` in crates/node/src/proc_stats.rs
- AC-8: `node_stats_count_the_connections_the_server_holds_and_has_accepted` in crates/node/tests/it/nodes_routes.rs (run 2026-12-09, `cargo test -p oss-node --features writer,coordinator,reader --test nodes_routes`, 27 passed)

AC-7 was run on 2026-12-08 (`cargo test -p oss-node --all-features --lib`, the nodes_stats, proc_stats and gate_tests cases); the lines above date from 2026-12-03. The mapping of each gate counter to its pool field is `each_gate_counter_lands_in_its_own_pool_field` in crates/node/src/nodes_route/gate.rs.

Run on 2026-12-11: `cargo test -p oss-node --all-features --test nodes_routes` (31 passed), `cargo test -p oss-node --all-features --lib nodes_route::io` (3 passed), `cargo test -p oss-transport --test wire loopback` (the new case seen failing to compile before the counters existed).

- AC-9: `node_stats_measure_the_file_system_and_draw_the_transport_counters` in crates/node/tests/nodes_routes/io_stats.rs, and `a_real_directory_reports_a_capacity_that_adds_up`, `mountinfo_gives_point_type_and_device_with_escapes_decoded` and `diskstats_sectors_become_kilobytes_and_queue_is_the_weighted_time` in crates/node/src/nodes_route/io/fs.rs
- AC-10: `both_ends_count_the_frames_and_bytes_a_call_moves` in crates/transport/tests/it/wire/loopback.rs (client and server wire bytes equal), and `node_stats_measure_the_file_system_and_draw_the_transport_counters` for the section's shape
