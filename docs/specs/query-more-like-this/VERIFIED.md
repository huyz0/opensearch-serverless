# Verified: `more_like_this` over like texts

- AC-1: `every_parameter_is_read_and_the_defaults_are_opensearch_s` and `what_opensearch_refuses_is_refused_with_its_message` in crates/reader/src/dsl/queries/more_like_this_tests.rs
- AC-2: `the_fields_must_be_text_or_keyword_and_be_named` in crates/reader/src/dsl/queries/more_like_this_tests.rs
- AC-3: `the_like_texts_are_counted_in_java_hash_order_less_noise_and_unliked_words`, `a_like_text_counts_its_first_five_thousand_tokens` and `a_keyword_field_s_text_is_one_word_and_minimums_cover_every_count` in crates/reader/src/dsl/queries/more_like_this_tests.rs
- AC-4: `a_search_matches_and_scores_as_the_disjunction_of_the_interesting_words` in crates/reader/src/dsl/queries/more_like_this_tests.rs
- AC-5: `texts_and_distinct_words_past_their_limits_are_refused` in crates/reader/src/dsl/queries/more_like_this_tests.rs
