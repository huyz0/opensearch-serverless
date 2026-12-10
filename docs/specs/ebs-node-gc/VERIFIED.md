# Verified: per-node GC

- AC-1: NOT-RUN: the stripe-watch pass is built in GC-ii.
- AC-2: PARTLY MET. `a_deleted_indexs_shard_is_let_go_unless_answered_since_the_look_up` in crates/node/src/local_copy/tests/shed.rs (being answered, or answered after the look-up began, kept; answered before a later look-up, let go; red with the guard refusing any shard answered since start; a confirmation begun before its pins holds the shard, red with `holds` reading pins only). NOT-RUN: the mark held and the next pass (GC-ii).
- AC-3: NOT-RUN: GC-ii.
- AC-4: NOT-RUN: GC-ii.
- AC-5: NOT-RUN: GC-ii.
- AC-6: NOT-RUN: GC-ii.
- AC-7: NOT-RUN: GC-ii.
- AC-8: PARTLY MET. `the_start_check_keeps_what_it_cannot_decide_or_an_index_still_uses` in crates/node/src/ebs_drain/tests/wiring.rs (a failed descriptor read keeps its index's shards and names them as failed; red with failed reads not reported). NOT-RUN: a failed stripe read and the mark (GC-ii).
- AC-9: PARTLY MET. `a_prune_removes_the_lines_of_shards_no_longer_held_and_writes_nothing_else` and `a_confirmation_added_while_the_prune_decides_keeps_its_line` in crates/cluster/tests/holdings/prune.rs (the second red when the prune decides outside the record's lock: the confirmation's add wrote nothing and the line was removed); the start's release uses the same prune, `a_holder_restarted_after_its_index_was_deleted_lets_its_copies_go` in crates/node/tests/ebs_repair_walk_boot.rs still passes. NOT-RUN: the pass's removes (GC-ii).
- AC-10: PARTLY MET. `the_start_check_finds_shards_of_gone_indices_with_one_read_an_index` in crates/node/src/ebs_drain/tests/wiring.rs counts the unnamed shard. NOT-RUN: in node stats (GC-ii).
- AC-11: NOT-RUN: GC-ii.
- AC-12: NOT-RUN: GC-ii and GC-iii.
