# Verified: Dashboards request parameters

- AC-1: `ignore_unavailable_on_field_caps_skips_the_names_that_are_no_index` (`crates/node/tests/it/search_several.rs`)
- AC-2: `msearch_url_parameters_that_tune_are_accepted_and_the_total_can_be_a_number` (`crates/node/tests/it/msearch_url_params.rs`)
- AC-3: `msearch_header_values_are_read_as_text_as_stock_reads_them` (`crates/node/tests/it/msearch_url_params.rs`), seen red on a numeric preference; `unsupported_headers_answer_a_refused_item` (`crates/node/tests/it/msearch.rs`) keeps an array of arrays refused.

Seen red: both tests failed with `contains unrecognized parameter` before the parameters were added.
