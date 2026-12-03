# `dfs_query_then_fetch` over one shard: verified

Run on 2026-12-03 (Linux cloud container). The tests were written after the code. Each was seen red by undoing, once each, the refusal over an index's shards, over several indexes, over a view's shards, the routed one-shard exception, the parse that marks the type, and (after review) the view's deadline being moved before the refusal, the scroll's refusal, and the suggest-only condition's query and aggregation terms.

- AC-1: `over_one_shard_dfs_answers_as_query_then_fetch`, `dfs_over_one_shard_makes_the_requests_the_search_without_it_makes` (crates/node/tests/it/search_dfs.rs); `tuning_parameters_change_nothing` (crates/node/tests/it/search_url_params.rs)
- AC-2: `over_several_shards_dfs_is_refused_and_one_routed_shard_is_served`, `a_view_of_several_shards_refuses_dfs_and_one_of_one_serves_it` (crates/node/tests/it/search_dfs.rs); `dfs_is_refused_over_several_shards_unless_only_suggestions_are_asked` (crates/reader/src/dsl/url_params.rs); `dfs_runs_over_a_scroll_of_one_shard_and_is_refused_over_several` (crates/node/tests/it/scroll.rs)
