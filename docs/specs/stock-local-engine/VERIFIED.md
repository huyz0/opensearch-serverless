# Stock local engine: verified

Part 1, extraction, 2026-12-28:

- AC-1: `cargo test -p oss-shard-engine -p oss-writer` (56 engine tests moved with the code into crates/shard-engine/tests/it, 725 writer tests plus `a_record_reaches_the_engine_with_every_field` for the write-log mapping), `cargo clippy --all-targets --all-features -p oss-shard-engine -p oss-writer -p oss-node -p oss-stock-engine -- -D warnings` and `scripts/no-stock-tests.py` (121 gates and 4 whole targets without the stock feature) green; the new crate's manifest names no serverless crate, held by `scripts/check-layering.py`.
- AC-2: `scripts/check-layering.py` and `scripts/selftest-checks.py` green with the shifted layers (`scripts/tree-checks.sh`).
- AC-3: NOT-RUN: part 2 (the stock `LocalShard`) is not built yet.
- AC-4: NOT-RUN: part 2.
- AC-5: NOT-RUN: part 2.
- AC-6: NOT-RUN: part 2.
- AC-7: NOT-RUN: part 2.
- AC-8: NOT-RUN: part 2.
