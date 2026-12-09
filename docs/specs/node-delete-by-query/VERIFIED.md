# Verified

- AC-1: `the_matching_documents_are_deleted_and_counted`. Seen failing with the condition dropped.
- AC-2: `the_matching_documents_are_deleted_and_counted` (the recorded query holds the match clause).
- AC-3: `a_document_rewritten_since_the_search_conflicts`
- AC-4: `max_docs_stops_the_walk`
- AC-5: `a_request_this_node_cannot_serve_is_refused`
- AC-6 and AC-7: the tests in crates/node/tests/server/by_query_route/uri_query.rs
