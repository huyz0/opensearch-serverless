# Hedged GETs on page-cache misses: verified

Run with `cargo test -p oss-blob --features emulator` on 2026-12-03 (Linux sandbox; every number here is provisional: an in-process emulator behind injected latency, never real S3). AC-8 was also run with the leg's `enter_scope` removed and seen to fail (0 of 2 requests charged).

- AC-1: `ac1_off_sends_the_inner_requests_and_starts_no_thread`
- AC-2: `ac2_a_first_answer_inside_the_delay_sends_one_request`
- AC-3: `ac3_a_held_first_is_hedged_and_the_second_answers`
- AC-4: `ac4_a_first_that_answers_after_the_second_was_sent_wins_unhedged`
- AC-5: `ac5_a_failed_first_is_covered_by_the_second_and_both_failing_is_an_error`
- AC-6: `ac6_a_missing_key_or_range_returns_at_once_after_one_request`
- AC-7: `ac7_unhedgeable_gets_send_one_request_and_start_no_thread`
- AC-8: `ac8_the_legs_requests_are_the_callers`
- AC-9: `ac9_the_staging_reservation_comes_back`
- AC-10: `ac10_apply_reads_the_settings_and_keeps_the_old_value_out_of_bounds`, `read_hedging_is_a_dynamic_switch_that_defaults_off_at_50_ms`, `a_register_snapshot_steers_the_read_hedge_and_a_bad_value_keeps_the_old_one`, `the_readers_store_hedges_a_slow_ranged_get_when_the_hedge_is_on`
- AC-11: `hedge_delay_is_off_at_zero_and_the_setting_until_puts_are_seen`, `hedge_delay_is_at_least_the_95th_percentile_of_recent_puts`, `hedge_delay_scales_a_blob_larger_than_the_median`, `hedge_delay_remembers_only_the_last_128_puts`
- AC-12: `hedged_gets_against_a_slow_tail`: 3,000 ranged GETs of 64 KiB, 8 threads, 20-30 ms plus a seeded 250 ms tail. A 2% tail: p99 250.2 to 75.5 ms, p50 25.1 to 25.2 ms, GETs 3,000 to 3,065 (+2.2%), 65 hedges sent and all 65 won, process CPU 180 to 540 ms (+0.12 ms a GET). A 10% tail: p99 250.2 to 250.5 ms (no gain: the 95th percentile is the tail, so the delay rises to it), GETs +6.0%. The switch stays off by default: the win is real, but it costs a measured 2 to 6% more GETs and CPU, so it is a setting (`serverless.store.get_hedge.enabled`).
