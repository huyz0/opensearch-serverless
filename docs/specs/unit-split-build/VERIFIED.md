# Unit split build: verified

All in `crates/writer/tests/it/split_build/` (`mod.rs`, `publish.rs`, `limits.rs`), on the in-process emulator. Each was seen red against a planted fault in the builder (noted per criterion).

- AC-1: `the_halves_hold_exactly_the_parents_live_documents_each_where_its_routing_goes`. Red when soft-deleted documents were kept, and when custom routing was ignored. It also asserts the parent's commit holds a fully deleted segment.
- AC-2: `a_nested_block_goes_whole_with_its_parent_document`. Red when each document was decided alone.
- AC-3: `the_halves_carry_the_parents_commit_data_and_continue_its_sequence_numbers`. Red without the parent's user data.
- AC-4: `a_half_is_published_at_term_one_with_no_writer_and_its_first_writer_publishes_over_it`. Red when a half was published with a writer.
- AC-5: `a_split_of_another_layout_or_of_a_unit_with_nothing_published_writes_nothing`.
- AC-7: `a_build_the_node_will_not_grant_memory_for_is_refused_before_it_writes`. Red when the gate's answer was ignored.
- AC-8: `an_unowned_publish_that_loses_to_another_unowned_one_is_stale`. Red when an unowned lost swap matched a writer-less commit as its own.
- AC-6: `a_build_reads_each_parent_blob_once_and_writes_one_blob_and_one_register_a_half`.
- `decode_id`: `every_kind_of_id_decodes_to_what_was_encoded`, `no_bytes_and_bad_utf8_decode_to_nothing` in `crates/doc/src/lucene/uid_decode.rs`.
