# Verified: repair walk

Each planted fault named was put in, seen to fail the tests named, and taken out.

Slice a: index names in records.

- AC-1: `lines_carry_an_index_name_and_are_ordered_by_shard_name` in crates/format/src/holdings.rs. `a_shard_is_recorded_once_with_its_index_and_matched_by_its_name`, `a_reconcile_writes_names_learnt_and_keeps_names_not_known_now`, `a_name_that_does_not_fit_is_recorded_as_the_shard_alone` and `clear_matches_named_lines_by_shard_name` in crates/cluster/tests/holdings/named.rs. The existing holdings tests pass unchanged: `cargo test -p oss-cluster --test holdings`. Red with lines ordered by the whole line, with the index name unchecked, with a line naming no index replacing a recorded name, with no fallback to the shard's name alone, with the chunk chosen by the whole line, with clear matching whole lines, with a reconcile not writing names learnt, with removes matching whole lines, and (after the code reviews) with a bare line in a batch dropping the name given earlier in it, with the size fallback keeping recorded names, with a reconcile counting a write it did not make, and with a shard given twice to a reconcile keeping the bare line.
- AC-2: `the_record_names_the_index_a_writer_said` in crates/node/src/copy_confirm/tests/answering.rs. `a_restarted_holder_records_exactly_what_its_disk_holds` in crates/node/tests/ebs_copy_confirm_boot.rs (the name taken off the record comes back from the pins at the restart's reconcile). Red with the holder recording the shard alone, and with the restart's reconcile given shard names alone.

Slices b and c are not built yet.

- AC-3: NOT-RUN: slice b, not built yet.
- AC-4: NOT-RUN: slice b, not built yet.
- AC-5: NOT-RUN: slice b, not built yet.
- AC-6: NOT-RUN: slice b, not built yet.
- AC-7: NOT-RUN: slice c, not built yet.
- AC-8: NOT-RUN: slices b and c, not built yet.
- AC-9: NOT-RUN: slice b, not built yet.
