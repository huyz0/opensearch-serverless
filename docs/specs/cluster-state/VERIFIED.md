# `_cluster/state`: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test cluster_state` and the unit test `cluster_state_route::tests`. The first four tests were seen red (404) with the route not mounted in the rig; the bound tests were added after review, and the read-stop one was seen red with the callback's error ignored in `each_found`.

- AC-1: `the_metrics_that_hold_no_index_are_answered_without_a_request` in crates/node/tests/it/cluster_state.rs, and `metrics_are_read_as_stock_reads_them` in crates/node/src/cluster_state_route.rs.
- AC-2: `metadata_blocks_and_routing_come_from_the_descriptors`.
- AC-3: `the_bare_form_reads_every_index_once_and_an_alias_once` (the `cluster_state.bare.requests` row).
- AC-4: `what_cannot_be_answered_is_refused`.
- AC-5: `past_its_bounds_a_request_is_refused_and_reads_no_further` (the `cluster_state.refused.requests` row) and `an_answer_past_its_byte_bound_is_refused_rather_than_cut_short`.
