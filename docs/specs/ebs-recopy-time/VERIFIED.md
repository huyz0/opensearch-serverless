# Verified: drain and AZ-loss re-copy time

- AC-1: `a_lost_zones_copies_come_back` in crates/node/tests/ebs_recopy_measure.rs ran three cells twice on 2026-12-10, on today's code and again with R0 (`RECOPY_MEASURE_REPEAT=2`); RESULTS.md records both, provisional. It prints re-copy time and its ratio to the pace's floor, pending time apart, ranged and whole GETs, deletes, bytes, busy refusals and whole resends, and gated-publish p50/p99 before and during the repair. Dropped expired asks are not printed yet (they exist from R2 on). NOT-RUN: R2 and R1 cells.
- AC-2: NOT-RUN: slice 2.
- AC-3: NOT-RUN: slice 2.
- AC-4: NOT-RUN: slice 2.
- AC-5: NOT-RUN: slice 2.
- AC-6: NOT-RUN: slice 2.
- AC-7: NOT-RUN: R1 not built.
- AC-8: NOT-RUN: R3 not built.
- AC-9: `a_records_chunks_are_read_several_at_once_with_one_read_each`, `a_failed_read_stops_the_walk_with_its_error` and `chunks_a_clear_keeps_come_back_in_chunk_order` in crates/cluster/tests/holdings/parallel.rs pass (`cargo test -p oss-cluster --test holdings`), each seen failing under a planted fault (one reader at a time; a read error ignored; the kept chunks left unsorted). The first test counts one read a chunk; the rig's repair fell from 60 to 79 s to 10 to 32 s (RESULTS.md).
