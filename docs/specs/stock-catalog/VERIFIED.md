# Verified: stock catalog

Run 2026-12-25: `cargo test -p oss-node --all-features --lib -- stock::catalog`, 15 passed; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` clean. Each fault below was planted, its tests seen red, then removed.

- AC-1: `recorded_stock_states_have_no_serverless_index_and_read_nothing` (single-node states 5, 10, 15, 16 and three-node states 2 to 53).
- AC-2: `a_marked_index_maps_to_its_view`, `an_ebs_marker_maps_to_ebs` (caps equal `EngineCaps::of_settings` of a serverless descriptor naming the mode), `each_recorded_state_after_the_marker_maps_to_its_own_view` (single-node states 2 to 16 holding the logs index; the field count grows at the recorded mapping update). The markers are planted in decoded recordings: no recording carries one yet.
- AC-3: `a_removed_marker_is_refused_by_name_and_the_index_stays_serverless`, `a_changed_marker_is_refused_and_the_mode_kept`, `malformed_markers_are_refused_by_name`. Seen red: the removed marker read as a stock index (the guard branch skipped); a marker accepted whatever its value.
- AC-4: `publications_read_the_bucket_only_for_an_index_whose_settings_changed` (in-process emulator's meter: 50 GETs for 50 indices first seen, 1,050 after 1,000 settings changes, total unchanged over 1,000 mapping-only, stock-only and no-metadata publications). Seen red: the record re-read whenever the index's metadata version moved.
- AC-5: `a_create_splits_its_settings_for_the_manager_and_the_bucket`, `the_composite_settings_read_the_bucket_record_for_serverless_keys`, `a_record_naming_another_mode_than_the_marker_is_refused`.
- AC-6: `a_mapping_not_compressed_by_stock_or_too_large_is_refused` (seen red with the inflate bound removed), `bucket_records_round_trip_and_refuse_what_is_not_one`.
- AC-7: `git diff --stat origin/main` lists only `crates/node/src/stock/catalog/`, `docs/specs/stock-catalog/`, the `mod catalog;` line of `crates/node/src/stock/mod.rs` and the `marker.rs` entry of `scripts/check-mode-branches.py`; `python3 scripts/check-mode-branches.py` ok.
