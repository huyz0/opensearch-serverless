# Writer push sender: verification

- AC-1: `a_published_commit_goes_once_to_each_target_as_published` (node, `src/push_sender/tests.rs`).
- AC-2: `a_target_that_fails_does_not_stop_the_others` (node, `src/push_sender/tests.rs`).
- AC-3: `with_no_targets_or_pushing_off_nothing_is_sent` (node, `src/push_sender/tests.rs`).
- AC-4: `readers_that_answered_open_are_remembered_until_one_says_not` and `a_shard_with_no_open_reader_is_not_remembered` (node, `src/push_sender/tests.rs`).
- AC-5: `the_remembered_shards_stay_within_the_bound` (node, `src/push_sender/tests.rs`).
- AC-6: `a_reader_with_the_shard_open_hears_of_commits_after_placement_ranks_it_lower` and `a_push_only_other_builds_hear_of_skips_the_open_readers_of_this_build` (node, `src/push_sender/tests.rs`).
- AC-7: `an_unanswered_push_is_sent_again_when_due_until_the_reader_answers` and `a_newer_publish_replaces_the_push_owed_to_a_reader` (node, `src/push_sender/tests/retry.rs`); `a_silent_reader_is_probed_after_each_longer_wait_and_given_up_after_its_attempts` and `a_newer_push_keeps_the_readers_wait_and_replaces_the_owed_one` (node, `src/push_retry/tests.rs`).
- AC-8: `a_silent_reader_placement_still_ranks_is_sent_nothing_but_probes`, `a_dead_reader_of_a_busy_shard_costs_one_probe_a_wait_and_is_given_up` and `a_reader_that_never_answers_is_given_up_and_no_longer_counted_open` (node, `src/push_sender/tests/retry.rs`).
- AC-9: `a_reader_silent_past_its_attempts_but_still_leased_hears_the_commit_when_back` and `a_reader_back_after_its_probe_gets_the_newest_commit_of_each_shard_it_was_owed` (node, `src/push_sender/tests/retry.rs`); `a_silent_reader_that_keeps_its_lease_is_probed_on_at_the_longest_wait` (node, `src/push_retry/tests.rs`).
- AC-10: `a_reader_that_fails_while_catching_up_is_owed_the_rest_without_sending_it`, `a_round_catches_up_at_most_its_bound_and_the_next_probe_sends_the_rest` and `many_sends_go_at_most_max_parallel_at_once` (node, `src/push_sender/tests/retry.rs`); `past_the_bound_a_failed_push_is_dropped_and_an_owed_one_still_replaced` and `probes_go_to_at_most_the_readers_asked_for_and_the_rest_stay_due` (node, `src/push_retry/tests.rs`).
- AC-11: `the_worker_sends_a_lost_push_again_with_no_new_commit` (node, `src/commit_push/tests.rs`).
