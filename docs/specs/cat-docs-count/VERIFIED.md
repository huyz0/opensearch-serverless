# Verified: `_cat/indices` document columns from each live commit

Run on 2026-12-08 in a Linux sandbox: `cargo test -p oss-node --all-features --test cat_routes --test cat_docs` (12 and 1 passed), `cargo test -p oss-coordinator --all-features --test it cat` (15 passed). The new test was seen red before the columns existed (the table drew no document column).

- AC-1: `the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_docs.rs
- AC-2: `the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_docs.rs
- AC-3: `the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_docs.rs
