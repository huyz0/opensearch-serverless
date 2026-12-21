# Verification

- AC-1: `metadata_selectors_match_leaf_paths_once_for_one_get` exercises exact, mixed and wildcard selectors on a nested path and multi-field, both route spellings, containers and misses.
- AC-2: `metadata_selectors_filter_stored_and_default_settings` checks filtering and `a_settings_read_nests_what_the_descriptor_holds_as_core_does` covers nested output.
- AC-3: `metadata_selectors_reject_bad_flags_before_storage` checks malformed flags against an empty meter. `a_field_mapping_read_names_the_fields_and_refuses_what_it_cannot_serve` covers bare defaults on a geo_point and explicit defaults on a keyword.
- AC-4: `metadata_selectors_charge_expansion_to_the_request_pool` allows one leaf, rejects a second and retries with room. `metadata_selectors_match_leaf_paths_once_for_one_get` and `metadata_selectors_filter_stored_and_default_settings` assert deltas for every operation in the emulator.
