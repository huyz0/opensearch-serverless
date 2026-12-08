# Verified: ism-refresh-analyzers

- AC-1: `refresh_answers_the_plugins_shape_with_primary_shard_counts_and_alias_members` in crates/node/tests/server/ism_refresh.rs, against the shapes of fixtures/stock-plugins/ism-refresh.json.
- AC-2: `refresh_refuses_a_missing_index_and_no_index_like_the_plugin` in crates/node/tests/server/ism_refresh.rs.
- AC-3: `refresh_refuses_a_wildcard_and_all` in crates/node/tests/server/ism_refresh.rs.
