# Verified: the commit manifest's live document count

Run on 2026-12-03 in a Linux sandbox.

- AC-1: `a_count_round_trips_and_sits_between_the_lengths_and_the_ordinals`, `a_manifest_without_the_key_has_an_unknown_count`, `a_count_that_is_not_a_whole_number_is_refused` in crates/format/tests/manifest_docs.rs (red first: the first run did not compile without the encoder).
- AC-2: `a_shard_with_no_commit_has_no_count`, `the_count_is_the_live_documents_of_every_segment_of_the_commit` in crates/writer/tests/it/shard_docs.rs.
- AC-3: `a_published_commit_carries_its_live_document_count` in crates/node/tests/roles/manifest_docs.rs (red first: with the writer not handing the count to its publisher the register read -1, not 2).
