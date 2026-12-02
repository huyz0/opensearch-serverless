# Index maintenance calls: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test server maintenance_route` and `cargo test -p oss-node --all-features --lib security_authz`.

- AC-1: `each_maintenance_call_answers_the_index_shards_and_does_nothing` (object count unchanged; `Cluster::owner` panics if asked). Seen red (404) with the routes unregistered.
- AC-2: `each_maintenance_call_answers_the_index_shards_and_does_nothing`.
- AC-3: `a_parameter_stock_cannot_parse_and_the_index_less_forms_are_refused` (seen red with the checks removed) and `each_maintenance_call_answers_the_index_shards_and_does_nothing` (the ints and pairs stock takes).
- AC-4: `a_parameter_stock_cannot_parse_and_the_index_less_forms_are_refused`.
- AC-5: `the_maintenance_calls_need_their_index_action_and_the_index_less_forms_all_access` in crates/node/src/security_authz/tests.rs.
