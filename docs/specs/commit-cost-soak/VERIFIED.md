# Verified

Emulator with a latency profile, in-process: counts are exact for the run and any timing is provisional. The decision is in the spec; no default is flipped.

- AC-1: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-2: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-3: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-4: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs (the opening bound was loosened from exact to within a tenth and four requests on 2026-11-26, on Huy's decision: one CI run measured 557 against 555)
- AC-5: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs

Node packs with the collector on, same rig (`node_packs_cost_against_the_defaults`, ignored, run by hand on 2026-11-30, one run, provisional): write and idle 180 requests against 204 with switches off (PUT 118 against 140), takeover 1,012 against 1,043, opening 943 against 982, write p99 254.4 ms against 253.7 ms. Staging takeover in the same rig: 1,101 against 1,042 with staging; the 36 extra PUTs are the recovery commit of acknowledged writes the register lacked. `COMMIT_COST_TRACE=1` prints the takeover's PUTs by key class.
