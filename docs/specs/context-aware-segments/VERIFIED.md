# Verified: context-aware segments (slice 1)

Slice 1 so far: the plain-writer partition API (lucene-rust), the shard's per-partition flush, the setting, the root `context_aware_grouping` mapping, and the node wiring. Criteria with no evidence below are NOT-RUN, not passed.

- AC-1: `the_setting_is_true_or_false_known_and_static` in crates/node/src/create_settings/context_aware.rs (the setting is registered at create, bool-checked and static, so an update is refused by the existing static-setting path); `the_setting_is_read_from_the_descriptor_and_is_off_by_default` in crates/node/src/writer/opener/context_aware.rs
- AC-2: `a_context_aware_shard_flushes_one_partition_a_segment` in crates/writer/tests/it/context_aware.rs (the bucket .si attribute); the .fnm attributes are lucene-rust's (its interleaved-partitions test, in the lucene-rust repo)
- AC-3: NOT-RUN: a serverless merge test; the merge rule is lucene-rust's (its natural-merges-take-one-partition test, in the lucene-rust repo)
- AC-4: `a_document_without_the_grouping_field_takes_the_default_partition` and `enabled_without_a_grouping_field_every_document_takes_the_default_partition` in crates/writer/tests/it/context_aware.rs; a delete tombstone's default partition: NOT-RUN
- AC-5: `a_grouping_of_one_mapped_field_is_kept_and_written_back`, `a_grouping_is_refused_as_stock_refuses_it`, `a_grouping_script_is_not_served_yet` in crates/doc/tests/context_aware_grouping.rs; `a_context_aware_grouping_is_refused_unless_the_create_enables_the_setting` in crates/node/src/index_route/mapping_tests.rs
- AC-6: `a_shard_without_context_aware_records_no_partition` in crates/writer/tests/it/context_aware.rs (no attribute, one segment); byte-identity of segments: NOT-RUN
- AC-7: NOT-RUN: `index.context_aware.max_partitions` is not built yet
- AC-8: NOT-RUN: no S3 request count; segments are one blob each, and the measurement above shows 200 segments for 200 partition runs, so PUTs scale with partition changes and the slice does not meet the criterion
- AC-9: NOT-RUN: memory not measured; throughput (provisional, release build, in-memory directory, 20,000 small writes, one run each): off 138 ms and 173 ms, on with one partition 149 ms (about +8%, the second parse of the source, within the off runs' spread), on with eight partitions in runs of 100 writes 600 ms (4x) and 200 segments against 2. The hand-run measurement is `the_cost_of_partitioning_a_write` in crates/writer/tests/it/context_aware_cost.rs; it asserts nothing
- AC-10: NOT-RUN: a reopen test over published segments is not written yet
- AC-11: NOT-RUN: the update-across-partitions test is not written yet
- AC-12: `a_context_aware_shard_flushes_one_partition_a_segment` in crates/writer/tests/it/context_aware.rs shows runs share a segment; the alternating-bulk and 2-segments-for-six-interleaved-writes cases: NOT-RUN (this slice flushes at every partition change, so interleaved writes make a segment per run; the spec's per-partition buffers are not built)
