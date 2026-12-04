# Verified: a wildcard or `_all` index name says an alias is needed

- AC-1: `what_is_not_an_index_is_refused_before_it_costs_more_than_a_read` in crates/node/tests/server/index_route/mapping_get.rs
- AC-2: `a_pattern_or_all_points_to_an_alias_and_a_plain_name_does_not` in crates/node/src/search_open.rs
