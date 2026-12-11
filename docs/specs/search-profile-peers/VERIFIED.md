# Peer legs of a search in the profile: verification

Run in the cloud sandbox with `cargo test -p oss-blob --lib cost` and `cargo test -p oss-node --features reader,writer,coordinator --test insights_cluster`.

- AC-1: `a_call_is_added_to_its_node_and_a_thread_without_a_tally_adds_nothing` (blob, `src/cost_peers_tests.rs`).
- AC-1 (across threads): `a_worker_that_enters_the_tally_adds_to_the_request` (blob, `src/cost_peers_tests.rs`).
- AC-2: `calls_past_the_named_nodes_are_added_to_others_and_nothing_is_lost` (blob, `src/cost_peers_tests.rs`).
- AC-3: `the_ask_to_a_writer_is_a_leg_of_the_search_that_waits_on_it` (node, `src/tail_fresh_observed_tests.rs`: a no-grant ask inside a tally adds one call under the writer's name, one outside adds none). `a_profiled_search_that_asked_a_writer_names_it` (node, `tests/insights_cluster.rs`) checks the shape and that a listed node is the writer; whether the reader asks depends on a grant timing, so it does not require an ask (a version that did turned main red).
- AC-4: `a_profiled_search_says_where_its_time_went` is the existing test of the profile; no new test of an absent profile.
- Names: `a_node_name_with_quotes_and_backslashes_stays_valid_json` (node, `src/search_profile.rs`) and `the_others_entry_is_sorted_with_the_nodes` (blob). `slowest_node` skips the `others` entry by construction; no test makes `others` the longest.
