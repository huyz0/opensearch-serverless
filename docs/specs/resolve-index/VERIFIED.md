# `_resolve/index`: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --features writer --test resolve_index`. All four tests were seen red (404, no handler) with the route unregistered.

- AC-1: `a_name_an_alias_and_a_stream_answer_as_stock_does`.
- AC-2: `a_list_and_a_prefix_pattern_answer_every_name_once_sorted` (the hint-naming-an-index assertion seen red with the alias short cut taking any remembered name) and `the_match_cap_holds_for_the_request_not_each_pattern` (seen red with each pattern given the whole cap).
- AC-3: `a_missing_name_is_skipped_and_a_form_not_served_is_refused` (each refusal checked to send no store request).
- AC-4: `a_name_costs_one_read_and_each_alias_it_names_one_more` (seen at 5 GETs before an alias already read stopped being read again; an alias asked alone costs one GET; a pattern's requests checked against the `resolve.pattern.requests` row).
