# Stock shard allocation, deciders: verified

2026-12-30, on the branch of its PR. `cargo test -p oss-stock-allocation`: 48 passed (36 unit, 12 in `it`). `cargo llvm-cov -p oss-stock-allocation`: 95.7% of lines. `scripts/tree-checks.sh`: exit 0.

- AC-1: `every_recorded_decision_is_javas` in crates/stock-allocation/tests/it/deciders.rs, against `deciders.txt` recorded by `DeciderRecordings.java` from the 3.10.0 jars with `-ea`: 279 questions over 17 cases, every type and every debug answer (label, type, explanation) equal; without debugging, a NO is Java's bare constant and anything else a list. Seen red: with the awareness ceiling compared by `>=`, 46 of 274 differed; with the first cluster filter inverted, 28 of 274; with a shrunken index's initial-recovery nodes joined by AND, 4 of 279; with the composite never stopping at a bare NO, 145 of 279. Restored, all pass.
- AC-2: `excluding_yes_keeps_only_the_other_answers_and_ignored_nodes_say_no`, `a_decider_answers_always_for_what_it_does_not_judge` in crates/stock-allocation/src/deciders/tests.rs; `a_composite_is_its_lowest_answer` in crates/stock-allocation/src/decision.rs; the recorded answers without debugging (AC-1).
- AC-3: `glob_is_javas`, `every_key_matches_its_node_field`, `and_needs_every_value_or_needs_one`, `tier_empty_and_null_values_are_dropped` in crates/stock-allocation/src/deciders/node_filters_tests.rs.
- AC-4: coverage above; `scripts/tree-checks.sh` exit 0.
