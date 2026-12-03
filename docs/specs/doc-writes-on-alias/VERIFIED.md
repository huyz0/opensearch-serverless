# Verified: document writes and reads through an alias

- AC-1: `documents_are_written_and_read_through_an_alias_of_one_index` in crates/node/tests/server/boot_doc_alias.rs (seen red, 404, without the resolution)
- AC-2: `documents_are_written_and_read_through_an_alias_of_one_index` in crates/node/tests/server/boot_doc_alias.rs
- AC-3: `documents_are_updated_and_deleted_through_an_alias` in crates/node/tests/server/boot_doc_alias.rs
- AC-4: `an_alias_of_several_indexes_writes_to_its_write_index_and_refuses_a_get` in crates/node/tests/server/boot_doc_alias.rs, and the member choice in `a_write_goes_to_the_write_index_or_the_only_index` and `a_read_needs_an_alias_of_one_index` in crates/node/src/descriptor_routes/doc_alias.rs
- AC-5: `an_alias_of_several_indexes_writes_to_its_write_index_and_refuses_a_get` in crates/node/tests/server/boot_doc_alias.rs
- AC-6: `a_data_stream_keeps_its_answer_and_a_moved_alias_is_seen_at_once` in crates/node/tests/server/boot_doc_alias.rs
- AC-7: `documents_are_updated_and_deleted_through_an_alias` in crates/node/tests/server/boot_doc_alias.rs (a bulk update item's index); the single resolution of an update is by construction, the write naming the member the read used
- AC-8: `a_get_through_an_alias_costs_one_register_read_and_an_mget_reads_it_once` in crates/node/tests/server/boot_doc_alias.rs, counting every request on the S3 emulator: a get through the alias makes exactly one more than on the index, and an mget of four items through it as many as one; `a_data_stream_keeps_its_answer_and_a_moved_alias_is_seen_at_once` for the alias read fresh
