# Verification

- AC-1: `a_create_writes_the_descriptor_and_acknowledges` checked the exact create acknowledgement and verified that the descriptor retains three primary shards. `acknowledgements_have_the_stock_fields_and_escape_the_created_name` checked JSON encoding of the name.
- AC-2: `a_delete_removes_the_descriptor_heads_and_unowned_bytes` checked the delete response and its storage effect. `a_missing_index_is_404_and_several_names_are_refused` checked the body of a successful skip with `ignore_unavailable=true`.
- AC-3: `cargo test -p oss-compat --test node_cluster` passed all 24 tests on Linux without stripping the extra fields. The HTTP index-administration selection passed 188 tests. The acknowledgement code only formats the response after the existing index operations.

A live OpenSearch 3.10.0 replay returned HTTP 200 and the exact expected field set for create, delete and an ignored missing index. The initial Rust node's compatibility adapter stripped the extra fields, and the initial stock ISM replay expected the create field as a known difference. Both adapters now compare the stock field sets directly.

The stock ISM replay with the old gap list failed on the three create steps that now match. `the_stock_recording_replays_with_only_the_listed_gaps` passed with the corrected list, and `the_stock_runner_steps_replay_on_a_booted_cluster` passed on Linux.
