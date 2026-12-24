# Stock cluster-state customs: verified

First PR (core customs without nested named values), 2026-12-24.

- AC-1: `every_recorded_custom_round_trips_and_its_diffs_apply`.
- AC-2: `every_recorded_custom_round_trips_and_its_diffs_apply`.
- AC-3: `every_name_a_stock_node_knows_is_decoded_or_refused_with_a_reason`, `every_decoded_custom_has_recorded_bytes`, `every_codec_registers_once`.
- AC-4: `a_refused_custom_is_refused_by_name_and_never_decoded`, `the_stub_refuses_every_custom_by_name`.
- AC-5: `every_truncation_of_a_recorded_custom_is_an_error`, `every_corruption_of_a_recorded_custom_is_an_error_or_another_value`.
- AC-6: `a_diff_that_removes_more_than_there_are_is_refused`, `a_diff_drops_the_oldest_and_appends`.
- AC-7: `scripts/check-port-map.py` prints `check-port-map: ok`.
- AC-8: `decoded_fields_are_the_values_the_node_was_given`.
