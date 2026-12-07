# Verification

Base main `011fccdd56f93769b927f02d86fb55f2b4b2a8bd`, pinned Lucene Rust
`33d52ed0d59cd27ff70d93b0672bb0bedf3bb5e2`. The focused evidence below was collected on the implementation working tree.
The associated PR records the exact committed head, required full gate, hosted
checks and final independent reviews; focused results alone are not sign-off.

- AC-1: `native_core_analysis_matches_stock_rest_through_get_and_post` passed
  all 48 recorded GET/POST global/index token responses. The stock release
  reports 3.10.0, build `b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea`, Lucene
  10.6.0. Two independent 62-step REST recordings were equal with only `took`
  normalized. Before the fix, this test returned the expected 400 refusal on
  `simple unicode GET global` where stock returned 200.
- AC-2: `native_core_setup_refuses_a_small_pool_and_releases_the_request`
  passed the 48 KiB low-pool refusal and subsequent standard requests.
  `cold_and_warm_english_http_setup_fit_the_fixed_reservation` passed all four
  analyzers: small core peaks 60,359/54,560/56,365 bytes, each at most the existing
  65,536-byte reservation. The shared large-input window reached an upper bound
  of 798,542 bytes; each request charged at least 1,280,424 bytes, including
  458,752 native bytes. The initial repeated-window harness hit its unchanged
  2 MiB sanity bound after English/simple passed; holding one server and all
  client inputs across the large-input window fixed the measurement setup.
  `setup_refuses_one_byte_below_and_runs_at_its_reservation_limit` also passed
  all four production factories at their exact charge and one byte below,
  for zero and 4,097 input bytes, with released reservations.
- AC-3: `native_core_calls_keep_cold_open_and_warm_zero_store_costs` passed
  for all three analyzers. Global calls add zero operations/bytes. An empty
  index cold open adds two GETs, one GetRange, zero other operations and 364
  read bytes; the following warm GET adds zero operations/bytes. Emulator
  observations are not production S3 measurements.
- AC-4: `native_core_analysis_keeps_the_token_limit_boundary` passed the
  10,000/10,001-token cases for each core analyzer. The complete English HTTP
  binary passed 10 tests, including existing English/pin/unavailable/missing
  index behavior. The broader analyze tests and mapped built-in regression
  passed, including standard/keyword, unknown keys/analyzers/index, array gaps
  and the original 10,000-token boundary.
- AC-5: `mapped_core_analyzers_match_stock_analysis_and_refreshed_searches`
  passed all 62 stock steps through the booted HTTP node over the S3 emulator,
  with the tail overlay disabled. Bulk item outcomes, both refresh envelopes,
  hits, scores and tokens are exact; only `took` is normalized. The exposure inventory
  and remaining gaps are in `docs/lexical-api-inventory.md`.

Commands so far: `cargo test --locked -p oss-node --all-features --test
english_analyze -- --nocapture` (10 passed in 0.25 s, 46.16 s incremental
compile/link); the same command selecting `english_analyze_memory` (one test,
0.09 s, 5.65 s compile/link). The pre-fix command failed two selected cases in
0.01 s after an 8m46s dependency rebuild. The booted stock replay passed in
0.40 s after 5m51s compile/link for its feature set.
`cargo nextest run --locked --all-features -p oss-node --lib --test it --test
server -E 'test(setup_refuses_one_byte_below_and_runs_at_its_reservation_limit) |
test(analyze::) | test(builtin_analyzers)' --test-threads 4` passed 10 tests
across three binaries in 0.881 s (2,751 filtered out), after 51.23 s build. `scripts/tree-checks.sh --quiet`
and `git diff --check` passed before this evidence document was added.

Linux x86-64, 4-CPU quota, 16 GiB memory, Rust 1.97.1, nextest 0.9.152 and
cargo-llvm-cov 0.9.3; `target/`, configured x86-64-v3 flags, three compiler jobs,
debug info disabled, test symbols stripped and incremental compilation off.
The setup had existing artifacts/data/toolchain but required rebuilding the
current dependency pin and profile. These timings are not cold-setup or
performance improvement claims. No production endpoint, deployment or live
cloud object storage was used. Remaining unexposed analysis parameters and
other engine features are outside this slice.

Before full qualification, the documented coverage-file pooling option was
validated on this host with `oss-types`: both default and pooled layouts passed
all 16 tests concurrently, and their complete JSON reports were exactly equal
(six files, 96.9762% line coverage). The instrumented probe and node ELF binaries
retain build IDs. This permits the constrained-host opt-in
`LLVM_PROFILE_FILE_NAME='coverage-%b-%4m.profraw'` with normal cleanup; it does
not reuse old profiles, reduce test scope or change the 95% floor.
