# Verified count request query source

- AC-1: `a_count_with_q_counts_that_query` checks absent and zero-length request bodies and a body query on its own. `q_counts_and_searches_the_same_over_two_shards` checks the coordinator path.
- AC-2: `a_count_rejects_the_url_query_family_when_the_body_supplies_the_query` checks GET and POST, all six names, sorted reasons, whitespace, an empty JSON object and a body query.
- AC-3: `a_count_rejects_a_url_query_companion_without_q` and `cat_count_draws_what_count_answers_in_stock_columns` exercise the shared count path.
- AC-4: `a_count_distinguishes_an_empty_chunked_body_from_a_json_object` and `a_count_uses_the_inflated_body_to_detect_request_content` exercise HTTP framing and decoding. The implementation adds no storage calls.

- AC-5: `a_count_reports_unknown_and_unconsumed_parameters_together` checks the combined error set. `a_count_rejects_a_url_query_before_a_body_lookup_runs` checks zero lookup calls and zero target storage operations. Both tests failed on the initial implementation and passed after moving the validation before storage work.

The stock 3.10.0 loopback node returned 400 for `q` with an object or whitespace, and for a companion without `q`. It accepted the URL query with no content, including a gzip stream that inflates to empty. On the Rust baseline, both rejection regressions returned 200. After the change, the Linux URI-query suite passed all 10 tests and standalone cat count passed its test, over the in-process S3 emulator. The `oss-rest` library suite passed 130 tests with five ignored.

The final Linux count run passed 20 tests and the separate cat count test passed again. The REST unit suite passed 130 tests with five ignored. The connection-limit integration test failed once with an unexpected EOF and passed when rerun on its own.
