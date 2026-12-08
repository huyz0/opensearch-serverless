# Verified: quorum write log, writer side

Sub-slice 2a. Each planted fault named was put in, seen to fail the test named, and taken out.

- AC-1: `every_field_round_trips_through_the_text` (red with uppercase hex written), `malformed_values_are_refused` (red with an epoch above the floor accepted, with a leading zero accepted, with a missing final newline accepted, and with a node named twice in a fragment accepted), `bounds_are_kept_both_ways` (red with a fragment of no replicas or more than three accepted, and with the 64 KiB check on decode removed), `the_key_names_the_node_under_the_base`, in crates/format/tests/log_ensemble.rs.
- AC-2: `the_first_open_creates_the_register_and_later_opens_raise_the_floor` (red with an absent register swapped instead of created, and with the new epoch numbered after the last kept epoch instead of the floor), `a_conflict_answers_the_value_now_and_never_writes_over_it`, `an_ambiguous_error_reads_and_decides_by_the_nonce` (red with every re-read taken as landed), `a_late_landing_shows_by_its_nonce_and_can_be_closed_empty` (red with a repeat close written again), `a_full_register_refuses_an_open_without_writing`, `a_value_past_its_byte_bound_is_room_not_a_bad_value` (red with a byte-bound refusal reported as a bad value), `a_backend_holding_less_than_the_bound_is_room_too` (red with the backend's bound reported as exhausted), `a_conflict_naming_no_generation_is_decided_by_the_nonce` (red with every conflict taken as moved), `a_nonce_opens_once_and_the_last_epoch_number_is_never_passed` (red with a reused nonce accepted, and with the floor's limit unchecked), `a_close_that_failed_or_started_stale_never_reports_closed` (red with an unseen write from a moved register reported as possibly landing), `a_stored_value_past_the_read_buffer_is_corrupt_not_transient` (red with it reported as a store error); `a_late_landing_shows_by_its_nonce_and_can_be_closed_empty` is also red with a close matching the epoch number without its opener, in crates/cluster/tests/log_ensemble.rs. The previous process's open epoch refusing opens is the writer's rule, sub-slice 2c (NOT-RUN: not built yet).
- AC-3: NOT-RUN: built in a later sub-slice.
- AC-4: NOT-RUN: built in a later sub-slice.
- AC-5: NOT-RUN: built in a later sub-slice.
- AC-6: NOT-RUN: built in a later sub-slice.
- AC-7: NOT-RUN: built in a later sub-slice.
- AC-8: NOT-RUN: built in a later sub-slice.
- AC-9: NOT-RUN: built in a later sub-slice.
- AC-10: NOT-RUN: built in a later sub-slice.
- AC-11: NOT-RUN: built in a later sub-slice.
