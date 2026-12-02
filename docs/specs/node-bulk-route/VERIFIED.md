# Verified: a writer node serves `_bulk`

- AC-1: `a_bulk_applies_its_items_by_post_and_put_with_and_without_an_index` in crates/node/tests/server/bulk_route.rs
- AC-2: `a_refused_item_fails_alone` in crates/node/tests/server/bulk_route.rs
- AC-3: `refresh_follows_the_parameter` in crates/node/tests/server/bulk_route.rs
- AC-4: `a_bad_body_and_an_unknown_index_are_answered` in crates/node/tests/server/bulk_route.rs
- AC-5: `a_body_of_several_slices_is_applied_whole` in crates/node/tests/server/bulk_route.rs
- AC-6: `an_item_without_an_id_gets_a_time_based_one` and `require_alias_refuses_an_index_that_is_not_one` in crates/node/tests/server/bulk_route.rs
- AC-7: `a_bulk_whose_answers_outgrow_the_body_pool_is_refused` in crates/node/tests/server/bulk_route.rs; `a_body_that_cannot_hold_the_first_slice_ends_the_request`, `a_hold_refused_after_a_slice_applied_answers_it_and_fails_the_rest`, `a_hold_refused_for_a_slice_s_texts_fails_only_what_follows` `a_hold_refused_for_the_last_slice_s_texts_answers_whole`, `a_hold_refused_as_the_body_ends_answers_whole`, `each_operation_left_is_named_as_its_action_names_it` and `a_malformed_line_in_the_rest_ends_the_list_with_its_error` `a_later_slice_refused_the_budget_answers_what_applied_and_fails_the_rest`, `a_body_that_fails_in_the_rest_ends_the_list_with_one_failed_item` and `each_index_a_request_names_is_held_with_its_items` and `the_indexes_a_request_names_can_fill_its_body` in crates/writer/tests/it/bulk_charged.rs
