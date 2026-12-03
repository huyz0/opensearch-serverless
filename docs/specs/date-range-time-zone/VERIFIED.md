# Verified: date_range time_zone

Recorded on 2026-12-03.

- AC-1: `a_text_bound_is_read_in_the_zone_wherever_the_zone_is_given` (`crates/reader/src/aggs/bucket/date_range_zone_tests.rs`)
- AC-2: `date_math_rounds_on_the_zones_calendar` (`date_range_zone_tests.rs`)
- AC-3: `bounds_and_keys_are_printed_in_the_zone` (`date_range_zone_tests.rs`)
- AC-4: `a_zone_this_node_cannot_read_is_refused` (`date_range_zone_tests.rs`); `bad_bodies_and_unserved_options_fail_by_name` (`crates/reader/src/aggs/bucket/date_range_tests.rs`) now refuses an unknown region where it refused `+01:00`.

Seen red:
- AC-1 and AC-3 failed with the text bounds not re-read in the zone.
- AC-3 failed with the `format` printed at offset 0.
- AC-2 failed with date math read in UTC.

Run locally: `cargo test -p oss-reader --lib` (1,469 passed), `cargo clippy --workspace --all-features --all-targets -D warnings`, and the workspace `cargo doc -D warnings`. Not run locally: coverage and mutation, which are left to CI.
