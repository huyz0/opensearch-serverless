# Verification

- AC-1: `concurrent_ltr_loads_and_version_checks_share_the_gets` runs eight lookups in each phase. The emulator counted 3 GETs for the cold burst, 0 for the fresh burst and 1 for the expired burst with an unchanged marker. There were zero additional PUTs or LISTs.
- AC-2: `followers_share_a_failed_load_and_later_requests_try_again` waits for the follower to join a held flight before failing its GET. A later request performs a fresh read. `an_unrelated_key_can_finish_while_a_model_load_is_held` and `the_active_flight_limit_refuses_a_new_key_before_s3` cover independent progress and admission.
- AC-3: `clearing_an_active_ltr_load_keeps_it_out_of_cache_and_its_bytes_reserved` checks the retryable refusal, cache contents after the old load, and release after the last model or feature-set reference drops.

The focused reader and node LTR runs passed 78 tests, including the warm search request-count benchmark and allocator check.

On one serverless node with local RustFS, the 48-document, three-shard replay used a rescore window of 48. Thirty-two documents shared a routing key. In an earlier unskewed replay before coalescing, an eight-request cold burst returned a 429 from the open-indexes pool. With coalescing, all eight cold requests and all 80 subsequent warm requests returned 200. Cache stats recorded one miss during the cold burst and zero during the warm run.

The node-wide ledger showed 3 GETs and 826 bytes read during the cold burst. It showed zero reads and one PUT during the warm run. The node-wide counters do not attribute that PUT to a route. The emulator request assertions isolate the LTR resolver. Local elapsed latency was 7.4 ms median for the cold burst and 5.6 ms median, 9.1 ms p99 for the warm run, with up to eight clients. These figures describe the local emulator run.
