# Stock write path: verified

2026-12-29, on this change's branch, in the cloud sandbox (4 cores). Bench numbers are provisional: one machine runs three Java nodes, the Rust member, RustFS and the clients.

- AC-1: `cargo test -p oss-doc --test it fast_ahead`.
- AC-2: `cargo test -p oss-doc --test it fast_ahead`; with the admits check reduced to the plan identity check, `a_source_read_ahead_is_refused_once_the_mapping_or_numbering_changed` failed.
- AC-3: `cargo test -p oss-shard-engine --test it shard_read_ahead`; with the admits guard removed from `Shard::index_read`, or only its plan identity check, `a_source_read_against_another_shards_plan_is_read_again` failed (the foreign plan's document was refused: "a norm must be given exactly when the field has norms"). `cargo test -p oss-stock-engine --test engine_read_ahead --test engine_local`.
- AC-4: `cargo test -p oss-node --all-features --lib stock_shards::tests` (`a_mixed_bulk_read_ahead_answers_as_its_operations_one_by_one`, `only_unrouted_sources_want_a_plan_and_the_read_stops_at_its_byte_bound`; the latter failed while a source past the bound let a later small one be read); `cargo test -p oss-node --all-features --lib stock`: 651 passed.
- AC-5: release `oss-node`, `scripts/stock-rig/bench/datanode.py --clients 6 --rounds 2 --warm-rounds 1` (200,000 docs). Median docs/s and p99 ms, Rust against Java: 1 shard 75,724 / 10.2 against 87,506 / 24.8 (before: 70,516 Rust against about 83,000 Java); 3 shards 117,909 / 14.3 against 107,453 / 39.2 (before: 108k against 107k); 6 shards 118,813 / 17.3 against 95,943 / 47.3 (before: 119k against 99k). Answers equal, no failed query.

## Segments built outside the lock

2026-12-30, on this change's branch (lucene-rust at PR 1041's head), same sandbox.

- AC-6: `cargo test -p oss-shard-engine --test it shard_taken_flush` (6 pass).
- AC-7: `cargo test -p oss-stock-engine --test engine_taken_flush` (2 pass).
- AC-8: `cargo test -p oss-node --all-features --lib stock_shards`: 90 passed, 8 runs in a row. With a refresh bulk allowed to defer and take a flush, the four-thread test failed (the copy failed on its commit).
- AC-9: release `oss-node` of main (f1802d05) and of this branch, `scripts/stock-rig/bench/datanode.py --shards 1 --clients 6 --docs 800000 --rounds 2 --warm-rounds 0 --binary BINARY`, run main, branch, main, branch. Rust median docs/s: main 71,908 and 82,003; branch 102,916 and 108,434. Java in the same runs: 105,921, 114,026, 116,735, 119,407. Rust search p99 (queries after the load) main 28.9 and 26.0 ms, branch 22.7 and 25.0 ms. Peak resident MiB of the Rust member: main 446-524, branch 520-609. Answers equal in every round, no failed query. An earlier single run of the branch gave 101,078 against Java 102,311. After the review fixes, again new, main, new: Rust 109,254, 82,335 and 110,464 docs/s against Java 116,454, 119,371 and 119,799; Rust search p99 24.8, 24.0 and 24.5 ms; Rust peak MiB 523-616 against main 454-516.
- Reviews: two independent code reviews (one "do not merge", one "merge after fixes"), all findings fixed: a refresh bulk could take a flush and then commit with it in flight; a copy failed by one bulk could be shut and reopened while another bulk's build wrote into its directory; a panicking build left a flush in flight; holders could wait behind build after build; searches waited for builds; tests did not touch updates and deletes during a build or prove a bulk built anything.
