# Verified: a search skips the cold shards it provably cannot match, and caps the cold shards it opens

- AC-1: `a_java_date_and_integer_digest_is_read`, `a_java_long_digest_is_read`, `a_manifest_without_a_digest_has_none`, `a_written_digest_reads_back_and_sits_where_the_java_puts_it`, `an_empty_or_absent_digest_is_not_written`, `unknown_keys_types_and_incomplete_fields_are_dropped`, `the_union_keeps_only_fields_both_digest_alike_over_both_ranges` in crates/format/tests/manifest_digest.rs, over the Java's recorded manifests in fixtures/compat-blobs and fixtures/shell-blobs.
- AC-2: `the_digest_spans_every_segment_of_the_commit` and `after_deletes_and_a_merge_the_digest_still_covers_every_live_value` in crates/writer/tests/it/shard_digest.rs; both fail when the union over segments keeps only the first segment's bounds. The node hands the digest of the snapshot it publishes to the publisher (`WriterRole::publish_shard`).
- AC-3: NOT-RUN: the prune phase, next change.
- AC-4: NOT-RUN: the prune phase, next change.
- AC-5: NOT-RUN: the prune phase, next change.
- AC-6: NOT-RUN: the prune phase, next change.
- AC-7: NOT-RUN: the prune phase, next change.
- AC-8: NOT-RUN: the prune phase, next change.
- AC-9: NOT-RUN: the prune phase, next change.
- AC-10: NOT-RUN: the cap, a later change.
- AC-11: NOT-RUN: the prune phase, next change.
- AC-12: NOT-RUN: measured once the prune phase lands.
- AC-13: NOT-RUN: the prune phase, next change.
