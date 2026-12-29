# Verified: index `_recovery`, `_shard_stores` and `_cat/fielddata`

Run on 2026-12-03 in a Linux sandbox:
- `cargo test -p oss-node --all-features --test recovery_shard_stores`: 2 passed. The tests were seen red first, with no route ("no handler found"). The pattern and `ignore_unavailable` cases were seen red against the first version, which expanded a pattern with a GET for each match.
- `cargo test -p oss-node --all-features --lib security_authz`: passed. The rule test was seen red first, without its rows.

- AC-1: `recovery_and_shard_stores_answer_nothing_to_report` in crates/node/tests/it/recovery_shard_stores.rs
- AC-2: `recovery_and_shard_stores_answer_nothing_to_report` in crates/node/tests/it/recovery_shard_stores.rs
- AC-3: `cat_fielddata_has_stock_columns_and_no_row` in crates/node/tests/it/recovery_shard_stores.rs
- AC-4: `recovery_shard_stores_and_fielddata_rules` in crates/node/src/security_authz/tests.rs
