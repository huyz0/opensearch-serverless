# Verified: merge copy amplification

- AC-1: MET: `crates/writer/tests/merge_measure.rs` (`merge_amplification_and_copy_cost`, ignored, run with `cargo test -p oss-writer --release --test merge_measure -- --ignored --nocapture`); numbers in `docs/specs/ebs-merge-copies/RESULTS.md`, provisional.
- AC-2: NOT-RUN: MC-ii.
- AC-3: MET: `crates/node/src/boot/persisted_merge_tests.rs` (`the_merge_settings_come_from_the_register_not_the_environment`, `a_merge_value_the_setting_refuses_takes_the_default_and_is_named`, both seen failing with a moved entry removed) and `each_moved_knob_is_registered_and_its_default_is_the_environments`; existing merge tests pass: `crates/node/tests/writer_merge_budget.rs`, `crates/node/tests/writer_merge_push.rs`, `crates/node/tests/writer_merge_sweep.rs`, `crates/node/tests/writer_merge_takeover.rs` and the unit tests in `crates/node/src/writer/merging.rs` (`cargo test -p oss-node --all-features`).
- AC-4: NOT-RUN: MC-iii.
