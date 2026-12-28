# Verified: a lease renewal that did not land is tried again at the next tick

Tests run in the cloud sandbox and pass here. On the EBS branch each was seen failing with the retry off; on main, `a_renewal_the_store_failed_is_due_again_at_the_next_tick` fails with the lease thread not asking `renewal_failing`.

- AC-1: `a_renewal_the_store_failed_or_throttled_is_failing_until_one_lands`, `a_duplicate_lease_is_not_retried_early` and `a_renewal_that_landed_before_its_enrolment_failed_is_not_failing` in crates/cluster/tests/it/leases/nudge.rs.
- AC-2: `a_failing_renewal_is_tried_again_at_each_tick_until_it_lands`, `under_a_long_stamp_a_failing_renewal_is_tried_four_times_a_period` and `a_renewal_the_store_failed_is_due_again_at_the_next_tick` and `a_retry_is_spaced_from_a_renewal_asked_for` in crates/node/src/boot/renew_retry_tests.rs; `a_renewal_not_failing_is_due_once_a_period_even_when_it_failed` and `an_asked_renewal_is_due_now_and_keeps_the_period` in crates/node/src/boot/renew.rs. Phase kept: seen failing with a retry restarting the period.
