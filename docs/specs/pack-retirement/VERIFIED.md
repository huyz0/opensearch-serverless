# Pack retirement: verification

Emulator behind the in-process S3 front end, so request counts are exact. The tests were written before `PackRetirer` and `with_retirement` and failed to compile; the five-a-pass bound was seen failing with a planted off-by-one (`>` for `>=`: `at_most_four_nodes_are_retired_a_pass` red).

- AC-1: `a_pack_behind_a_gap_is_found_and_deleted` in crates/writer/tests/it/pack_retire.rs (pack at ordinal 20 behind a ledger reserved to 8), with `without_retirement_the_hidden_pack_stays` as the control.
- AC-2: `a_node_is_listed_once_across_passes_and_restarts` (a restarted collector lists nothing).
- AC-3: `two_retirements_record_one_listing` (the second retirement reads the first's record, no LIST).
- AC-4: `a_node_over_the_cap_is_recorded_and_never_listed_again` (11,000 packs in 11 epochs; nothing deleted).
- AC-5: `at_most_four_nodes_are_retired_a_pass` (4, then 6 the next pass).
- AC-6: `a_live_node_and_a_node_with_a_sidecar_are_not_retired`.
- AC-7: `without_retirement_the_hidden_pack_stays` (no LIST made).
- AC-8: `the_bytes_are_pinned` and `truncated_and_corrupt_records_are_refused` in crates/format/tests/it/pack_retired.rs.
