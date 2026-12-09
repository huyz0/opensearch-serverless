# Verified

All numbers are provisional (emulator, one machine, release build for CPU).

- AC-1: `a_filter_round_trips_and_keeps_every_term`, `a_known_set_pins_the_hash` (golden bytes, also computed by an independent Python implementation) in `crates/format/src/field_blooms.rs`; `filters_round_trip_beside_the_digest_and_the_bounds`, `filters_alone_parse_as_a_digest_and_a_manifest_without_them_is_as_before` in `crates/format/tests/manifest_field_blooms.rs`. The Java-recorded manifests still read (`manifest_digest.rs` unchanged and green).
- AC-2: `every_term_of_every_segment_is_in_the_filter_and_a_stranger_is_not` (two segments, multi-field leaf, analysed text) and `a_deleted_documents_term_stays_in_until_a_merge` in `crates/writer/tests/it/shard_field_blooms.rs`. The false-positive rate: `the_false_positive_rate_is_near_the_design` allows under 200 in 100,000 absent terms for a 256-term field (design about 6e-4, so about 60). NOT-RUN: a randomised property test over many term sets; the guard is the construction (every term sets its own bits) plus these.
- AC-3: `a_term_between_the_bounds_but_not_in_the_filter_excludes`, `an_and_match_on_a_text_field_excludes_on_one_missing_analysed_term`, `should_and_must_not_never_exclude_on_a_filter` in `crates/reader/src/prune_judge_tests.rs`, through the real lowering. NOT-RUN: the wholly required should-list judgement was not built, so nothing tests it.
- AC-4: `a_term_between_the_bounds_that_the_filter_lacks_skips_shards_at_the_numeric_cost` in `crates/node/tests/it/prune.rs`: 3 shards, 2 skipped, the answer equals the switch-off answer, a term the filter holds keeps all shards.
- AC-5: `a_term_between_the_bounds_that_the_filter_lacks_skips_shards_at_the_numeric_cost` in `crates/node/tests/it/prune.rs` adds no request: it spends `search.prune.ruled_out.requests` exactly (the budget row check in that test). Register growth: 20 keyword fields of 25 distinct terms over 10 segments write 1,923 bytes of filter JSON (15 of the 20 fit the 2 KiB budget, the rest read as "maybe"); one 256-term field is about 700 bytes.
- AC-6: dynamic follow: `the_registers_value_is_followed_and_a_refused_one_falls_back_to_the_default` in `crates/node/src/boot/follow.rs`. Start value: `the_register_sets_a_moved_knob_whatever_the_environment_says` and the knob test in `crates/node/src/boot/persisted_knob_tests.rs` (register value 64 read, default 256); with 0 `pruning_digest_with_blooms(0)` equals `pruning_digest()` (`a_field_over_the_term_cap_has_no_filter_and_zero_writes_none`).
- AC-7: `a_deleted_documents_term_stays_in_until_a_merge` in `crates/writer/tests/it/shard_field_blooms.rs`, and the unchanged quiet-head tests `a_shard_whose_head_could_hide_a_write_is_searched` and `an_open_shard_is_not_judged` in `crates/node/tests/it/prune.rs`. NOT-RUN: a segment added between publishes by a Java node.
- AC-8: malformed entries give no filter (`malformed_entries_give_no_filter_never_an_error`, `a_malformed_key_gives_no_filters_never_an_error`). Publish CPU, 20 keyword fields over 10 segments, 25 terms each: 63 µs per digest with 0, 493 µs with 256 (about 430 µs more per publish, release build).

Honesty notes: the CPU and register-size numbers in AC-5 and AC-8 come from a one-off harness that is not kept in the tree, so they are not reproducible from it. The path from the register value through `Publishing` to a refresh's published manifest has no end-to-end test (NOT-RUN); the node test injects the filter into the register by hand. A Java republish dropping the key is not tested against the Java shell (NOT-RUN).

## Follow-up measured, not built: a per-segment term filter in the manifest

Question: would a filter per segment (not per commit) let a cold shard open only the segments that can match? One-off harness, not kept in the tree, provisional: the node's merge settings (8 segments a tier, 10 at once, 64 MiB), a shard fed by 100 to 1,000 documents a refresh, release build.

| Workload | Segments after merging | A queried term sits in |
|---|---|---|
| 1,000 random tenants, 200 refreshes of 100 docs | 3 | 70% of segments on average |
| 50 random tenants, same feed | 3 | 93% |
| 1,000 random tenants, 24 refreshes of 1,000 docs | 8 | 68% |
| context-aware, one tenant a shard | 8 | 100% (the shard filter already decides) |
| a 20-value service field, any feed | 3 to 8 | 100% |

Reading: merging leaves 3 to 8 segments, so a per-segment filter could skip at most about 30% of a shard's segment opens, and only for a rare random term; the commit-wide filter of this change already skips the whole shard when no segment has the term. The cost is real: 8 segments at about 700 bytes a 256-term field is 5.6 KB for one field, past the 4 KiB register budget, and a field with 1,000 distinct terms per segment gets none. Decision: not built. What would change it: a workload that keeps many (more than about 20) unmerged segments in a published commit with sparse tenants, which this measurement did not find; re-measure then.
