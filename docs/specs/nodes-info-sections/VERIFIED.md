# Nodes info sections: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `the_asking_node_draws_os_and_process_and_a_peer_does_not` (node, `tests/nodes_routes/info_sections.rs`).
- AC-2: `the_asking_node_draws_os_and_process_and_a_peer_does_not` (node, `tests/nodes_routes/info_sections.rs`).
- AC-3: `the_asking_node_draws_os_and_process_and_a_peer_does_not` (node, `tests/nodes_routes/info_sections.rs`).
- AC-4: `a_metric_path_draws_only_the_sections_it_names` (node, `tests/nodes_routes/info_sections.rs`) and `only_the_asked_sections_are_drawn` (node, `src/nodes_info.rs`); `rust_names_become_stock_names` pins the arch and OS names.
- AC-5: `the_settings_and_cat_routes_are_always_served_and_health_once_a_source_is_given` (node, `tests/server/cluster_assemble.rs`).
