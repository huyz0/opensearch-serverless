# Verified: write auto-create

Run on 2026-12-08 in a Linux sandbox. The tests were written after the code and passed on their first run, so none of them was seen red; before the change a write to a missing index answered 404.

- AC-1: `true_and_false_allow_all_or_none`, `the_first_matching_pattern_decides_and_no_match_refuses`, `an_empty_pattern_is_refused_with_its_value`, `the_live_policy_follows_set_and_reset_and_ignores_a_bad_value` in crates/coordinator/src/auto_create.rs
- AC-2: `a_write_to_a_missing_index_makes_it_and_the_document_is_found` in crates/node/tests/server/boot_auto_create.rs
- AC-3: `a_bulk_makes_each_index_it_names_and_leaves_deletes_and_aliases_alone` in crates/node/tests/server/boot_auto_create.rs and `a_delete_and_a_require_alias_item_never_ask_the_target` in crates/writer/tests/it/bulk_auto_create.rs and `one_request_makes_at_most_a_hundred_indexes` there
- AC-4: `the_setting_refuses_names_and_a_minus_pattern_refuses_before_a_plus_one` in crates/node/tests/server/boot_auto_create.rs
- AC-5: `an_empty_pattern_is_refused_and_changes_nothing` in crates/node/tests/server/boot_auto_create.rs
- AC-7: `a_secured_administrators_write_to_a_missing_index_makes_it` in crates/node/tests/server/boot_auto_create.rs
- AC-6: `each_missing_name_is_made_once_and_a_refusal_fails_its_item_alone` in crates/writer/tests/it/bulk_auto_create.rs and `one_request_makes_at_most_a_hundred_indexes` there
- AC-8: `an_update_makes_the_index_then_answers_for_the_document` in crates/node/tests/server/boot_auto_create.rs (run 2026-12-09, 6 passed)
- AC-9: `a_role_without_the_auto_create_action_is_refused_and_nothing_is_made`, `a_role_with_the_action_makes_the_index_on_a_name_it_covers_only` and `a_system_index_is_not_made_by_a_caller_without_all_access` in crates/node/tests/server/boot_security_auto_create.rs (run 2026-12-09, 3 passed)
