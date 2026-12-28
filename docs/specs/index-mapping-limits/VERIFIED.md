# Verified: index mapping limits

Run on 2026-12-08 in a Linux sandbox. `growth_over_many_documents_keeps_every_field_past_the_default_limit` was seen red without the pending-growth fix (the review found it: earlier documents' fields were dropped from the descriptor). The doc-crate test `a_replayed_document_is_held_to_no_limit` and the total-fields test were seen red once, when the plain `parse` was made unbounded (it is the replayed parse, and its existing 1,000-field tests pinned the old behaviour); the node tests were written after the code and not seen red, as a create of these settings was a 400 before.

- AC-1: `total_fields_limit_applies_to_parse_merge_and_dynamic_growth`, `depth_limit_applies_to_mappings_objects_and_arrays`, `nested_fields_limit_counts_nested_objects`, `a_replayed_document_is_held_to_no_limit` in crates/doc/tests/it/limits.rs
- AC-2: `settings_flat_or_nested_set_each_limit_and_bad_ones_keep_the_default` in crates/doc/src/mapping/limits.rs
- AC-3: `mapping_limits_are_checked_stored_and_applied_to_the_create_mapping` in crates/node/tests/server/index_route/create_settings.rs
- AC-4: `mapping_limits_are_checked_stored_and_applied_to_the_create_mapping` in crates/node/tests/server/index_route/create_settings.rs and `an_update_adds_fields_up_to_the_indexs_total_fields_limit` in crates/node/tests/server/index_route/mapping_put.rs
- AC-5: `a_refused_update_changes_nothing` in crates/node/tests/server/settings_route.rs
- AC-1b: `an_index_with_a_raised_total_fields_limit_takes_documents_the_default_refuses` and `a_depth_limit_applies_to_a_written_document` in crates/node/tests/server/boot_mapping_limits.rs
- AC-1b (growth): `growth_over_many_documents_keeps_every_field_past_the_default_limit` in crates/node/tests/server/boot_mapping_limits.rs
