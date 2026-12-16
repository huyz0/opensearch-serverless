# Verified

- AC-1: `the_matching_documents_are_deleted_and_counted`. Seen failing with the condition dropped.
- AC-2: `the_matching_documents_are_deleted_and_counted` (the recorded query holds the match clause).
- AC-3: `a_document_rewritten_since_the_search_conflicts`
- AC-4: `max_docs_stops_the_walk`
- AC-5: `a_request_this_node_cannot_serve_is_refused`
- AC-6: `q_and_its_companions_make_the_query_and_need_no_body` and `q_replaces_the_body_query_and_a_bodyless_request_without_it_is_refused` in crates/node/tests/server/by_query_route/uri_query.rs
- AC-7: `size_is_max_docs_and_the_scroll_parameters_change_nothing` in crates/node/tests/server/by_query_route/uri_query.rs
- AC-8: `routing_values_visit_the_shards_they_route_to` in crates/node/src/by_query/uri_query.rs
