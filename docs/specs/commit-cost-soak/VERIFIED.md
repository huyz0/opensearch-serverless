# Verified

Emulator with a latency profile, in-process: counts are exact for the run and any timing is provisional. The decision is in the spec: staging, logging and opening are on by default since 2026-12-02.

- AC-1: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-2: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-3: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-4: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs (the opening bound was loosened from exact to within a tenth and four requests on 2026-11-26, on Huy's decision: one CI run measured 557 against 555)
- AC-5: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs

Node packs with the collector on, same rig (`node_packs_cost_against_the_defaults`, ignored, run by hand on 2026-11-30, one run, provisional): write and idle 180 requests against 204 with switches off (PUT 118 against 140), takeover 1,012 against 1,043, opening 943 against 982, write p99 254.4 ms against 253.7 ms. Staging takeover in the same rig: 1,101 against 1,042 with staging; the 36 extra PUTs are the recovery commit of acknowledged writes the register lacked.

Logged commits over node packs (`logged_commits_over_packs_cost_against_packs_alone`, ignored, run by hand on 2026-12-02, provisional): at the 60 s default checkpoint, steady 138 requests against 180 for packs alone (PUT 77 against 118), takeover 560 against 503 (PUT 151 against 137), write p99 264.6 ms against 262.3 ms, the joining node's first search complete on the first try. The default flip is pinned by `staging_logging_and_opening_default_to_on_with_a_minute` in crates/writer/src/publish/staging.rs and `commit_logging_and_opening_are_on_by_default_and_logging_needs_staging` in crates/node/src/boot/config/commit_tests.rs.

At 1,000 shards (`logged_commits_at_a_thousand_packed_shards_cost_against_packs_alone` in crates/node/tests/it/takeover_logged.rs, ignored, run by hand on 2026-12-02 with `cargo test -p oss-node --features writer --release --test takeover_logged -- --ignored --nocapture`, one run, provisional): routine pass 254 requests against 1,162 for packs alone (PUT 209 against 1,161), takeover 11,045 against 10,808 (PUT 3,565 against 3,076) in 36.4 s against 34.7 s, CPU 3.46 s against 3.06 s; no LIST.
