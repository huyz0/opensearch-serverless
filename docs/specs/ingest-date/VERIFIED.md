# Verified: ingest `date`

Run on 2026-12-08 in a Linux sandbox: `cargo test -p oss-coordinator --all-features` and the `ingest` filter of the `it` test. The tests were not run red first: before this change a pipeline holding `date` was refused at store time, which the old supported-list test pinned.

- AC-1: `date_writes_the_default_output_for_each_kind_of_format` in crates/coordinator/tests/it/ingest_date.rs
- AC-2: `date_tries_formats_in_order_and_reports_failures_as_stock_does` in crates/coordinator/tests/it/ingest_date.rs
- AC-3: `date_refuses_what_this_node_does_not_run` in crates/coordinator/tests/it/ingest_date.rs
