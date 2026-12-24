# Stock cluster state codec: verified

Skeleton, 2026-12-24.

- AC-1: `every_type_writes_back_to_its_bytes`, `unknown_tags_deep_nesting_and_non_maps_are_refused`, `settings_round_trip_every_value_kind`, `a_map_diff_round_trips_and_applies_in_java_order`, `a_complete_diff_carries_the_value_or_keeps_the_old_one`, `values_have_the_bytes_java_writes`, `a_map_diff_has_the_bytes_java_writes`, `hash_maps_and_sets_compare_without_order`.
- AC-2: `the_stub_refuses_every_custom_by_name`, `a_registered_custom_round_trips_by_name`, `a_second_codec_for_a_name_is_refused`, `a_codec_that_builds_another_name_is_refused`, `a_complete_custom_diff_carries_the_value_or_keeps_the_old_one`.
- AC-3: `only_the_shell_version_is_spoken`.
- AC-4: NOT-RUN: the model and codec land in the next PR.
- AC-5: NOT-RUN: the model and codec land in the next PR.
- AC-6: NOT-RUN: the model and codec land in the next PR.
- AC-7: `scripts/check-port-map.py` prints `check-port-map: ok`.
- AC-8: `room_reserved_up_front_is_capped`, `nesting_at_the_limit_is_read_and_a_huge_count_reserves_little`, `keys_have_the_bytes_java_writes`.
