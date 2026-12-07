# Combined verification pending

The exposure prototype was rebased onto output-budget fix `b315d58a` after an
additional review found an escaped-output reservation defect. The original
prototype gate was interrupted at 5,787 passes, four SIGINT cancellations,
4,306 not run and 104 skips; no push occurred. Its preliminary bounds clearance
was superseded. The separate fix has a real keyword red/green regression and
its own independent reviews/qualification.

The evidence below records what must be rerun on the combined implementation;
this document is updated before its normal pre-push qualification.

- AC-1: NOT-RUN: rerun `native_core_analysis_matches_stock_rest_through_get_and_post` (48 stock REST analyze responses).
- AC-2: NOT-RUN: rerun `cold_and_warm_english_http_setup_fit_the_fixed_reservation`, now including escaped keyword and whitespace arrays, both inputs held across one window, a bounded streaming client and low-pool refusal/recovery. Also rerun exact production-factory boundary admission.
- AC-3: NOT-RUN: rerun `native_core_calls_keep_cold_open_and_warm_zero_store_costs` (global/warm zero; cold GET2/GetRange1 and 364 bytes).
- AC-4: NOT-RUN: rerun `native_core_analysis_keeps_the_token_limit_boundary` and standard/keyword/English/pin regressions.
- AC-5: NOT-RUN: rerun `mapped_core_analyzers_match_stock_analysis_and_refreshed_searches` (all 62 stock REST steps, tail overlay off).

The original stock 3.10.0 recording was collected twice and remained equal with
only `took` normalized. Its distribution build is
`b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea`, Lucene 10.6.0; archive SHA-512 was
verified. Response contents remain untouched through the rebase. The inventory
and unrelated remaining gaps are in `docs/lexical-api-inventory.md`.

The combined source was read independently by two reviewers against `b315d58a`,
including the generalized escaped-output test; both found no blocking or minor
findings. Runtime qualification remains required. No visibility, publication,
vector, auth, pool default, gate or threshold changes are included.
