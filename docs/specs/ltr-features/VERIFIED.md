# Verified: standalone LTR features

- AC-1: `a_standalone_feature_is_put_read_listed_and_deleted_in_its_store` in crates/node/tests/server/ltr_routes.rs (seen red, no handler, before the routes)
- AC-2: `a_standalone_feature_is_put_read_listed_and_deleted_in_its_store` in crates/node/tests/server/ltr_routes.rs
- AC-3: `a_standalone_feature_is_put_read_listed_and_deleted_in_its_store` in crates/node/tests/server/ltr_routes.rs; the on-disk key in `the_learning_to_rank_sets_have_their_own_directories_and_a_model_may_be_larger` in crates/format/tests/it/doc_sets.rs
- AC-4: `a_feature_costs_what_a_feature_set_costs_and_nothing_lists` in crates/node/tests/server/ltr_routes.rs
- AC-5: `stored_features_join_a_set_by_name_or_prefix_and_merge_replaces` in crates/node/tests/server/ltr_routes.rs (seen red, no handler, with the route renamed away) and `a_trailing_star_is_a_prefix_and_a_plain_query_is_the_name` in crates/node/src/ltr_route/add_stored.rs
- AC-6: `stats_count_the_caches_and_the_stores_and_a_clear_forgets_a_store` in crates/node/tests/server/ltr_cache.rs (seen red, the field was absent)
