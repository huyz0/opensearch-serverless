# Stock write path: verified

2026-12-29, on this change's branch, in the cloud sandbox (4 cores). Bench numbers are provisional: one machine runs three Java nodes, the Rust member, RustFS and the clients.

- AC-1: `cargo test -p oss-doc --test it fast_ahead`.
- AC-2: `cargo test -p oss-doc --test it fast_ahead`; with the admits check reduced to the plan identity check, `a_source_read_ahead_is_refused_once_the_mapping_or_numbering_changed` failed.
- AC-3: `cargo test -p oss-shard-engine --test it shard_read_ahead`; with the admits guard removed from `Shard::index_read`, or only its plan identity check, `a_source_read_against_another_shards_plan_is_read_again` failed (the foreign plan's document was refused: "a norm must be given exactly when the field has norms"). `cargo test -p oss-stock-engine --test engine_read_ahead --test engine_local`.
- AC-4: `cargo test -p oss-node --all-features --lib stock_shards::tests` (`a_mixed_bulk_read_ahead_answers_as_its_operations_one_by_one`, `only_unrouted_sources_want_a_plan_and_the_read_stops_at_its_byte_bound`; the latter failed while a source past the bound let a later small one be read); `cargo test -p oss-node --all-features --lib stock`: 651 passed.
- AC-5: release `oss-node`, `scripts/stock-rig/bench/datanode.py --clients 6 --rounds 2 --warm-rounds 1` (200,000 docs). Median docs/s and p99 ms, Rust against Java: 1 shard 75,724 / 10.2 against 87,506 / 24.8 (before: 70,516 Rust against about 83,000 Java); 3 shards 117,909 / 14.3 against 107,453 / 39.2 (before: 108k against 107k); 6 shards 118,813 / 17.3 against 95,943 / 47.3 (before: 119k against 99k). Answers equal, no failed query.
