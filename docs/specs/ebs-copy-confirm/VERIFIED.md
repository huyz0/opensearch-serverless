# Copy confirmations and publish-after-copies: verified

Sub-part 2a.

- AC-1: `a_split_commit_fits_its_peer_calls_and_round_trips`, `bad_requests_are_refused_written_or_read`, `each_answer_round_trips_and_unknown_ones_are_refused` in crates/transport/src/actions/copy_confirm.rs
- AC-2: `ac2_each_live_holder_counts_once_and_nothing_else_counts` in crates/cluster/tests/copies.rs
- AC-3: `ac3_copies_must_span_the_rules_zones` in crates/cluster/tests/copies.rs
- AC-4: `ac4_the_holders_asked_cover_the_zones_first_then_follow_the_ranking`, `ac4_the_holders_asked_never_pass_the_bound_and_meet_a_rule_the_fleet_can` in crates/cluster/tests/copies.rs
- AC-5: `ac5_a_rule_out_of_bounds_is_refused` in crates/cluster/tests/copies.rs

Seen red, each planted and restored. In crates/transport/src/actions/copy_confirm.rs: `split_files` without its byte budget or its count cap, a set flag accepted, or a key unchecked on read or on write, fails AC-1. In crates/cluster/src/copies.rs: a confirmation's ephemeral id ignored, or a lease's expiry ignored, fails AC-2; the writer not counted fails AC-2 and AC-3; the zone count ignored fails AC-3 and AC-4; an unknown zone counted as a zone fails AC-3; the zone of a stale process counted fails AC-3; the writer asked, a node of a zone already spanned added, exclusions ignored, or a lease's presence taken for liveness, fails AC-4; `min_zones` past `min_copies`, or `min_copies` past 8, allowed fails AC-5.
