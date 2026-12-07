# Verification

Combined implementation `64761406` is based on independently qualified output
fix `b315d58a` ([PR #1772](https://github.com/huyz0/opensearch-serverless/pull/1772)).
The exposure PR records the final head, full gate, hosted checks and exact-head
reviews. Focused results are not sign-off.

- AC-1: `native_core_analysis_matches_stock_rest_through_get_and_post` passed all 48 GET/POST global/index stock responses, including case, punctuation, digits, supplementary UTF-16 offsets, stop gaps, empty/array input and 255/256-character token boundaries.
- AC-2: `cold_and_warm_english_http_setup_fit_the_fixed_reservation` passed small core peaks 60,359/54,560/56,365 bytes against 65,536 reserved. The large-input window reached 798,544 bytes against at least 1,280,437 charged. Escaped keyword/whitespace arrays peaked at 8,275,884/8,295,916 bytes against 15,404,616/15,483,205 reserved. Both inputs remain alive across one window; a bounded streaming client verifies full digests/lengths without retaining whole-response copies. Both 4 MiB cases refuse 429 then serve a small call; native setup also retains the 48 KiB refusal/recovery case. The new adequate-capacity array fixture uses a 24 MiB request pool within 40 MiB total; existing limits stay unchanged. The production-factory exact/one-byte-below boundary unit also passed all four names for zero/4,097 input bytes, with released charges.
- AC-3: `native_core_calls_keep_cold_open_and_warm_zero_store_costs` passed all three names: global/warm zero operations/bytes, cold empty-index GET2/GetRange1 with zero other operations and 364 bytes.
- AC-4: `native_core_analysis_keeps_the_token_limit_boundary` passed 10,000/10,001-token cases for every core analyzer. Standard/keyword, unknown inputs, English/pin/unavailable/index behavior and output sizing/growth/refusal units also passed.
- AC-5: `mapped_core_analyzers_match_stock_analysis_and_refreshed_searches` passed all 62 stock steps through the booted HTTP node over the S3 emulator with tail overlay disabled. Bulk outcomes, both refresh envelopes, hits, scores, tokens and response shapes are exact; only took is normalized. Inventory/remaining gaps: `docs/lexical-api-inventory.md`.

The combined focused run passed 24 tests in 6.220 s (1,620 filtered out), after
1m23s build. The additional factory-boundary run passed one case in 0.023 s
(1,064 filtered out):
`setup_refuses_one_byte_below_and_runs_at_its_reservation_limit`.
Selection: workspace/all-feature node lib, `it`, `english_analyze`,
`english_analyze_memory` and compat `node_cluster`, using the output/analyze/
English/core-stock expression. `cargo llvm-cov show-env --sh` and
`cargo nextest run --locked` executed assertions against the warm instrumented
target; no coverage report or cached qualification verdict was consumed.
The required pre-push gate retains normal cleanup and the 95% floor.

Stock build `b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea` reports Lucene 10.6.0.
Its archive SHA-512 was verified. Two independent recordings were equal with
only `took` normalized; their contents are unchanged through the rebase.
Pinned Lucene Rust: `33d52ed0d59cd27ff70d93b0672bb0bedf3bb5e2`.

The prototype returned the expected unsupported 400 before exposure. A later
bounds review found a shared escaped-output defect; its gate was interrupted
at 5,787 passes, four SIGINT cancellations, 4,306 not run and 104 skips, with
no push. That preliminary clearance is superseded. The independent prerequisite
fixes the real keyword red case (7,042,974 bytes peak vs 2,651,184 reserved)
and passed its full gate: 10,096 tests, 104 existing skips, 95.05% lines. This
exposure reuses the output helper unchanged.

Two independent reviews of the remaining diff against `b315d58a`, including
escaped arrays, found no blocking/minor findings. Final exact-head review
follows full qualification. Visibility, publication, vectors, auth, pool
defaults, gates and thresholds are unchanged.

Linux x86-64 Cloud, 4 CPU/16 GiB; Rust 1.97.1, nextest 0.9.152, llvm-cov 0.9.3;
three compiler jobs, x86-64-v3, debug info disabled, test symbols stripped and
incremental compilation off. Allocator/emulator observations are provisional;
production S3, cross-platform execution and unexposed APIs are not verified.
