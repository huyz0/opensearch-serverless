# `ebs` indices on stock members: verified

## Slice 1

2026-12-26, on the branch of its PR, with `cargo test -p oss-node --all-features --lib -- stock::config stock::data_plane::bucket boot::formation` (29 pass). Each new test of the first version was seen red with the change it pins turned off (the `+stock` check, the implied switches, the `search` role, the fleet read); the GET count of AC-1 read 3 with the record's settle turned off, 4 with it.

- AC-1: `a_stock_members_bucket_is_recorded_and_refused_to_serverless_nodes_and_back` (crates/node/src/boot/formation_tests.rs), `a_later_members_open_reads_the_record_once_and_writes_it_never` and `a_bucket_enrols_the_members_lease_and_writes_nothing_else` (crates/node/src/stock/data_plane/bucket_tests.rs, three objects) pass.
- AC-2: `a_member_serving_ebs_with_a_copy_directory_runs_the_quorum_log_and_holds_copies` and `what_a_member_does_not_run_is_refused_by_name` (crates/node/src/stock/config_tests.rs) pass.
- AC-3: `an_ebs_members_lease_names_its_zone_search_and_the_quorum_writer` passes.
- AC-4: `a_members_lease_tick_reads_the_fleet_once_a_period` passes.
- AC-5: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` and `cargo clippy -p oss-node --lib -- -D warnings` are clean; `cargo test -p oss-node --all-features --lib -- stock boot::` passes (699).
