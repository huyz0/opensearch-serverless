# Reader held shards: verification

- AC-1: `a_held_request_and_its_answer_round_trip` and `more_shards_than_the_bound_are_refused_both_ways` (transport, `tests/wire/held.rs`).
- AC-2: `each_named_shard_keeps_its_reader_and_a_held_one_answers_its_newest_commit`, `the_answer_carries_commits_up_to_its_bound_and_empty_entries_past_it` and `this_nodes_own_reader_is_not_kept` (node, `src/held_handler/tests.rs`).
- AC-3: `each_open_shard_is_told_to_its_writer_in_one_request_a_writer_and_only_once` (node, `src/held_announce/tests.rs`).
- AC-4: `a_crashed_writers_shards_are_told_to_their_new_writers_and_no_other` and `a_restarted_writer_is_told_again_and_one_that_kept_its_lease_is_not` (node, `src/held_announce/tests.rs`).
- AC-5: `a_lost_request_is_sent_again_at_the_next_pass_and_a_refused_one_is_not` and `a_lost_request_to_a_new_writer_is_sent_again_until_it_arrives` (node, `src/held_announce/tests.rs`).
- AC-6: `the_commits_an_answer_carries_are_taken_and_a_short_answer_is_dropped`, `a_shard_this_node_writes_is_not_sent_and_a_reopened_shard_is_told_again`, `a_revoked_departed_or_reading_only_node_is_no_writer` and `no_writer_means_nothing_is_sent_and_more_shards_than_a_request_takes_are_split` (node, `src/held_announce/tests.rs`).
- AC-7: `every_node_with_the_shard_open_hears_the_new_writers_commit_after_a_crash` (node, `tests/held_readers_wired.rs`).
