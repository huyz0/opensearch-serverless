# Copy confirmations and publish-after-copies: verified

Sub-parts 2a and 2b-i.

- AC-1: `a_split_commit_fits_its_peer_calls_and_round_trips`, `bad_requests_are_refused_written_or_read`, `each_answer_round_trips_and_unknown_ones_are_refused` in crates/transport/src/actions/copy_confirm.rs
- AC-2: `ac2_each_live_holder_counts_once_and_nothing_else_counts` in crates/cluster/tests/copies.rs
- AC-3: `ac3_copies_must_span_the_rules_zones` in crates/cluster/tests/copies.rs
- AC-4: `ac4_the_holders_asked_cover_the_zones_first_then_follow_the_ranking`, `ac4_the_holders_asked_never_pass_the_bound_and_meet_a_rule_the_fleet_can` in crates/cluster/tests/copies.rs
- AC-5: `ac5_a_rule_out_of_bounds_is_refused` in crates/cluster/tests/copies.rs
- AC-6: `ac6_a_confirmation_comes_after_every_file_is_copied_and_the_shard_recorded` in crates/node/src/copy_confirm/tests.rs
- AC-7: `ac7_a_draining_or_invalid_holder_or_a_failed_copy_is_refused` in crates/node/src/copy_confirm/tests.rs
- AC-8: `ac8_a_holder_whose_record_another_process_owns_confirms_nothing` in crates/node/src/copy_confirm/tests.rs
- AC-9: `ac9_concurrent_adds_share_one_write_and_each_gets_its_result`, `ac9_a_batch_error_reaches_its_own_callers_only`, `ac9_a_leader_that_panics_strands_no_caller` in crates/node/src/copy_confirm/tests/batch.rs
- AC-10: `ac10_the_handler_answers_with_the_holder_or_off_and_refuses_a_malformed_request` in crates/node/src/copy_confirm/tests.rs
- AC-11: `ac11_a_name_the_record_cannot_hold_is_refused_before_any_copy` in crates/node/src/copy_confirm/tests/batch.rs
- AC-12: `ac12_record_errors_are_refused_by_whether_asking_again_can_help` in crates/node/src/copy_confirm/tests/batch.rs

Seen red, each planted and restored. In crates/transport/src/actions/copy_confirm.rs: `split_files` without its byte budget or its count cap, a set flag accepted, or a key unchecked on read or on write, fails AC-1. In crates/cluster/src/copies.rs: a confirmation's ephemeral id ignored, or a lease's expiry ignored, fails AC-2; the writer not counted fails AC-2 and AC-3; the zone count ignored fails AC-3 and AC-4; an unknown zone counted as a zone fails AC-3; the zone of a stale process counted fails AC-3; the writer asked, a node of a zone already spanned added, exclusions ignored, or a lease's presence taken for liveness, fails AC-4; `min_zones` past `min_copies`, or `min_copies` past 8, allowed fails AC-5.

Seen red for 2b-i, each planted and restored. In crates/node/src/copy_confirm.rs: recording before copying fails AC-6 and AC-7; the first standing check dropped, or the one after the record, fails AC-7; an owner read answering false let through, or a fenced add answered `Busy`, fails AC-8; `Busy` instead of `Off` with no holder fails AC-10; the name check before the copy dropped, or a uuid with `/` allowed, fails AC-11; a store error let through to `Confirmed` fails AC-12, and a corrupt chunk answered `Busy` fails AC-12. In crates/node/src/copy_confirm/group.rs: the leader writing only its own name, a batch's result never forgotten, or an owner read per caller instead of per batch, fails AC-9; an unwinding leader counted as a reader of its result fails AC-9's panic test; a batch's write error dropped fails AC-9 and AC-12. A leader that leaves `leading` set hangs AC-9's tests rather than failing them (seen: the run stalled until killed).
