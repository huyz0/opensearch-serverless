# Trace id in query insights: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator` and `cargo test -p oss-transport --test wire insights`.

- AC-1: `a_search_is_found_across_the_cluster_by_its_trace_id` (node, `tests/insights_cluster.rs`: a writer and two search nodes, a search on one found through the other by its trace id, with the id and node in the record, and a search of no named trace not listed).
- AC-2: `a_trace_id_filters_the_live_list_and_is_written_on_the_entry` (node, `src/insights_live_tests.rs`).
- AC-3: `a_request_round_trips_and_refuses_every_cut` (transport, `tests/wire/insights.rs`).
- AC-4: `records_of_other_traces_are_dropped_whatever_the_peer_sent` (node, `src/insights_merge.rs`) and `a_search_is_found_across_the_cluster_by_its_trace_id` (upper-case id, 400 for a malformed one, no failed nodes). The live route is asked with the filter and answers none because the search has ended; no test lists a live entry of a trace across nodes.
- AC-5: `a_tenant_set_mid_request_is_carried_and_none_is_set_outside_one` (obs, `src/context.rs`). Not run: a booted search of a tenant's index showing the tenant in a log line; the test rig has no tenant naming.
- Not run: a mixed-build cluster; `GET /_trace/{id}` on the node named is the tracing feature's own and is not tested here.
