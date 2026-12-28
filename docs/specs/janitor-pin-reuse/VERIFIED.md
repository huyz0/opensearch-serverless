# Verified

Emulator, so any request number is provisional.

- AC-1: `a_blob_seen_under_a_snapshot_is_deleted_only_under_a_later_one` in crates/janitor/tests/it/gc.rs; `a_blob_goes_under_the_next_snapshot_not_the_one_it_was_first_seen_under` in crates/node/tests/roles/writer_janitor_reuse.rs
- AC-2: `a_blob_first_seen_under_an_old_snapshot_is_kept_when_a_later_one_pins_it` in crates/janitor/tests/it/gc.rs
- AC-3: `a_kept_pin_snapshot_saves_the_pass_its_two_listings` in crates/node/tests/roles/writer_janitor_reuse.rs (the meter shows two fewer LISTs on the second pass)
- AC-4: `an_unreferenced_blob_goes_on_the_second_sighting_and_then_the_shard_rests` in crates/node/tests/roles/writer_janitor.rs, and the other existing tests there and in crates/janitor/tests/it/gc.rs, which run with reuse 0 and pass unchanged
- AC-5: `a_failed_refresh_drops_the_kept_snapshot` in crates/node/tests/roles/writer_janitor_reuse.rs (the view cap case); NOT-RUN for the unfinished-capture and unreadable-view cases: no test yet
- AC-6: `a_clock_that_steps_back_does_not_let_a_sighting_go_under_the_same_snapshot` in crates/janitor/tests/it/gc.rs
- AC-7: `a_shard_a_kept_snapshot_pins_is_judged_again_under_a_fresh_one` in crates/node/tests/roles/writer_janitor_reuse.rs
- AC-8: `lowering_the_setting_to_zero_drops_the_kept_snapshot_at_once` in crates/node/tests/roles/writer_janitor_reuse.rs
- AC-9: NOT-RUN: both halves are built from one sequence number in one struct (`Cached` in crates/node/src/writer/janitor_pass.rs); no test drives a split
- AC-10: NOT-RUN: the knob is a config field `janitor_pin_reuse_millis` (default 0) with a setter on the pass, not yet a registered dynamic setting, and no new gate was added

Not covered: gate.sh, coverage and mutation sweeps were not run locally; the default stays 0 until the AC-3 counts are measured against crash, PIT and snapshot runs.
