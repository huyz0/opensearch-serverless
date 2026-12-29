# Verified: a writer hands a busy shard to the node placement now names

- AC-1: `a_shard_placement_gives_a_settled_member_is_handed_back_with_its_head` in crates/node/tests/it/writer_hand_back.rs
- AC-2: `the_new_owner_takes_a_handed_back_shard_with_its_documents` in crates/node/tests/it/writer_hand_back.rs
- AC-3: `with_the_setting_off_nothing_moves_and_nothing_is_asked` in crates/node/tests/it/writer_hand_back.rs
- AC-4: `a_shard_placement_keeps_here_stays_and_nothing_is_asked` in crates/node/tests/it/writer_hand_back.rs
- AC-5: `a_member_is_not_given_a_shard_until_it_has_been_seen_for_the_settle_period` in crates/node/tests/it/writer_hand_back.rs
- AC-6: `a_member_at_its_cap_is_not_given_a_shard` in crates/node/tests/it/writer_hand_back.rs
- AC-7: `an_idle_shard_stays_where_it_is` in crates/node/tests/it/writer_hand_back.rs
- AC-8: `a_node_missing_from_the_members_moves_nothing` in crates/node/tests/it/writer_hand_back.rs
- AC-9: `a_revoked_member_is_not_a_placement_owner` in crates/node/tests/it/writer_hand_back.rs
- AC-10: `one_pass_moves_at_most_its_share_and_the_next_pass_moves_the_rest` in crates/node/tests/it/writer_hand_back.rs
- AC-11: `a_pass_over_an_unchanged_fleet_with_nothing_to_move_asks_nothing` in crates/node/tests/it/writer_hand_back.rs
- AC-12: `a_group_forwarded_back_to_the_old_holder_is_refused_naming_the_new_owner` in crates/node/tests/it/writer_hand_back_race.rs
- AC-13: `a_hand_back_costs_what_the_table_says` in crates/node/tests/it/writer_hand_back.rs
- AC-14: `a_fleet_under_load_gains_a_node` in crates/node/tests/scale_out_evidence.rs (`--ignored`), results below.
- AC-15: `writes_racing_a_hand_back_land_once_and_none_is_lost` in crates/node/tests/it/writer_hand_back_race.rs; 15 runs in a row passed. Without the depth-1 path stepping aside, depth 1 moved only after all 160 writes (0 forwarded), which the test now fails.
- AC-16: `a_joiner_one_below_its_cap_is_sent_one_shard_by_one_of_two_senders` in crates/node/tests/it/writer_hand_back.rs
- AC-17: `a_pass_out_of_time_moves_nothing_more_and_the_next_moves_the_rest` in crates/node/tests/it/writer_hand_back.rs. `one_pass_moves_at_most_its_share_and_the_next_pass_moves_the_rest` failed in CI (7 moved, not 8) when eight moves took longer than the 50 ms floor; the tests now lift the floor.
- AC-18: `a_shard_placed_here_goes_to_a_writer_that_joins_later` in crates/node/tests/it/writer_hand_back.rs, and `an_owner_placed_again_over_joiners_is_the_owner_over_the_whole_fleet` in crates/cluster/tests/it/placement/joiners.rs (2,000 keys, 64 members and 5 joiners; fails when a joiner is compared by weight alone, the wrong way).
- AC-19: `a_shard_whose_owner_leaves_is_placed_again_over_every_writer` in crates/node/tests/it/writer_hand_back.rs; fails when a kept owner that left is not dropped.

Evidence for AC-14, provisional: debug build, one 4-core machine, in-process S3 front end with the Java test kit's latency (GET 20-30 ms, PUT 40-60 ms), lease 3 s, 8 indexes of 6 shards, two writers (30-document bulks every 20 ms, entry node round-robin) and two searchers (match query, round-robin, the joiner added once seen). 10 s steady, then n4 joins, 30 s observed. Three runs each way.

| | off (3 runs) | on (3 runs) |
|---|---|---|
| shards the joiner holds 30 s after joining | 0, 0, 0 | 7, 7, 7 (from 8 s after joining) |
| shards whose writes double-hop (placement owner is not the holder) | 7/48 each | 0/48 each |
| failed writes / searches | 0 / 0 | 0 / 0 |
| write p99 in the 30 s after the join, entry on an old node | 251 to 293 ms | 490 to 619 ms |
| write p99 in the last 10 s | 231 to 244 ms | 225 to 234 ms |
| search p99 on old nodes after the join | 187 to 195 ms | 203 to 242 ms |
| store requests in the 30 s after the join, GET / PUT / LIST | 4,489 to 4,612 / 1,701 to 1,739 / 0 | 4,322 to 4,349 / 1,806 to 1,860 / 0 |

Re-run on after the review fixes (time budget, shared room, backoff, depth-1 step-aside), two runs, same setup: the joiner held 7 and 6 shards 8 s after joining (the second reached 7 at 25 s), 0 misplaced at the end, 0 failed writes or searches, 0 LIST; write p99 after the join with entry on an old node 445 and 429 ms; last 10 s 233 and 325 ms; search p99 on old nodes after the join 248 and 227 ms; store requests in the 30 s after the join 4,201 and 4,307 GET-class, 1,826 and 1,891 PUT.

Re-run off after the depth-1 change (one run; the evidence runs at the default depth 8): write p99 after the join, entry on an old node, 231 ms, last 10 s 212 ms; search p99 on old nodes 193 ms; 7/48 misplaced; 4,333 GET-class and 1,686 PUT in the 30 s after the join; in line with the earlier off runs.

Requests per move (`the_requests_of_a_hand_back`, `--ignored`, three runs each, idle fleet, one write to every shard after the join): on minus off is 74 GET-class and 35 to 40 PUT over 7 shards moved, about 11 GET and 5 PUT a shard, 0 LIST. The extra PUT in the loaded run is mostly the joiner's own write log, now that it writes: the cost of a fourth writer, not of the move.

Not run: RustFS, a release build, a write rate that saturates the old nodes (so no throughput gain is shown, only the share moved), a crash after a join (shards moving twice), and more than four nodes.
