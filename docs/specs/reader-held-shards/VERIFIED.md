# Reader held shards: verification

- AC-1: `a_held_request_and_its_answer_round_trip` and `more_shards_than_the_bound_are_refused_both_ways` (transport, `tests/wire/held.rs`).
- AC-2: `each_named_shard_keeps_its_reader_and_a_held_one_answers_its_newest_commit`, `the_answer_carries_commits_up_to_its_bound_and_empty_entries_past_it`, `a_reminder_keeps_its_reader_and_carries_no_commit` and `this_nodes_own_reader_is_not_kept` (node, `src/held_handler/tests.rs`).
- AC-3: `each_open_shard_is_told_to_its_writer_in_one_request_a_writer_and_only_once`, `a_pass_with_nothing_changed_does_not_read_the_open_shards` and `a_crashed_writers_shards_are_told_to_their_new_writers_and_no_other` (node, `src/held_announce/tests.rs`); `the_generation_changes_when_an_index_comes_or_goes_and_not_on_a_search` (node, `src/open_indexes.rs`).
- AC-4: `a_crashed_writers_shards_are_told_to_their_new_writers_and_no_other`, `a_restarted_writer_is_told_again_and_one_that_kept_its_lease_is_not` and `an_index_made_again_under_its_name_is_told_again` (node, `src/held_announce/tests.rs`).
- AC-5: `a_writer_a_send_failed_to_waits_longer_each_time_and_a_refusal_counts_as_told`, `a_lost_request_to_a_new_writer_is_sent_again_until_it_arrives`, `a_writer_that_fails_does_not_hold_back_the_others` and `requests_to_several_writers_are_in_flight_at_once` (node, `src/held_announce/tests.rs`).
- AC-6: `the_commits_an_answer_carries_are_taken_and_a_short_answer_is_dropped`, `a_shard_this_node_writes_is_not_sent_and_one_closed_past_a_reminder_is_told_again`, `a_revoked_departed_or_reading_only_node_is_no_writer` and `no_writer_means_nothing_is_sent_and_more_shards_than_a_request_takes_are_split` (node, `src/held_announce/tests.rs`).
- AC-7: `every_node_with_the_shard_open_hears_the_new_writers_commit_after_a_crash` (node, `tests/held_readers_wired.rs`).
- AC-8: `each_writer_is_reminded_of_its_shards_without_commits_on_a_slow_beat` and `a_shard_this_node_writes_is_not_sent_and_one_closed_past_a_reminder_is_told_again` (node, `src/held_announce/tests.rs`).
- AC-9: `readers_told_on_many_threads_at_once_are_all_kept` (node, `src/push_sender/tests.rs`); `past_the_bound_the_shard_noted_longest_ago_is_forgotten`, `readers_are_added_and_removed_and_an_empty_shard_is_forgotten` and `a_forgotten_reader_leaves_every_shard_and_its_empty_shards_go` (node, `src/push_open/tests.rs`).
- AC-10: `a_shard_with_a_pushed_commit_waiting_answers_open` (node, `src/search_tests.rs`).
- AC-11: `with_the_setting_off_an_opened_shard_stays_on_its_commit` (node, `tests/commit_push_wired.rs`).
