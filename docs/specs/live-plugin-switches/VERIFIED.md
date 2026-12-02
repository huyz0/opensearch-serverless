# Live plugin switches: verified

Run on 2026-12-02 in a Linux sandbox:
- `cargo test -p oss-rest --lib router` (10 passed); AC-1's test was first seen to fail with every route live.
- `cargo test -p oss-node --all-features --test server -- boot_plugin_switches` (3 passed); each was first seen to fail with the register never applied to its flags.
- `cargo test -p oss-reader --lib ltr::models`.
- `cargo test -p oss-node --all-features --test server -- boot::a_booted_node_follows plugins_idle sql_ ppl_ reports_ async_search observability ml_ boot_plugin_switches` (166 passed).
- `cargo test -p oss-node --all-features --lib plugin_gates` (2 passed).
- `cargo test -p oss-node --all-features --test it -- plugin_builtin` (3 passed); AC-7's test was first seen to fail with `Duplicate` from the router when the taken list held only live routes.
- `cargo test -p oss-node --all-features --test server -- security_authz plugins_builtin boot_plugin_switches boot_retire` (24 passed).
- AC-3's test with a node of another cluster started last, holding the process's change hook: first seen to fail with the writer waiting for its poll, then passing once the update route applies what it writes.
- `cargo test -p oss-node --all-features --test frozen_process` (1 passed), its process reading the 3 s lease from the register.
- `cargo clippy -p oss-node -p oss-rest -p oss-cluster --all-features --all-targets -- -D warnings`.
- `cargo test -p oss-node --all-features --test server -- plugins_off_reads` (1 passed); AC-8's test was first seen to fail with `/ad/detectors/_version` and `/ism/managed/_version` read while off, from the job-pool passes, which did not check the switches.
- `cargo test -p oss-node --features reader,writer,coordinator --test plugins_off_memory` (1 passed, three runs, the same bytes each time: on 24,897,716, off at start 24,897,677, turned off 24,899,379; debug build, provisional); first seen to fail with 64 KiB planted in the off node.

- AC-1: `a_gated_route_is_absent_while_its_gate_is_off`
- AC-2: `a_plugin_turned_off_in_the_register_stops_answering_and_comes_back_on`
- AC-3: `a_peer_follows_the_switch_at_its_next_read`
- AC-4: `the_register_turns_a_plugin_off_and_on_and_an_unset_key_is_its_default`, `a_value_the_setting_refuses_leaves_the_flag`
- AC-5: `ism_ad_ltr_knn_and_nested_turn_off_and_on_while_the_node_runs`
- AC-6: `an_assembled_node_holds_the_sender_and_it_sends_nothing_while_notifications_are_off`
- AC-7: `a_built_in_turned_off_keeps_its_routes_and_is_listed_once_turned_on`
- AC-8: `ism_and_ad_read_nothing_while_off_and_read_again_once_on`
- AC-9: `plugins_switched_off_hold_no_more_heap_than_on`
