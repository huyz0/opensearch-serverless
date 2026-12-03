# Verified: disk-tier eviction chances

- AC-1: `the_disk_tier_eviction_chances_default_to_the_plain_clock_and_are_bounded` in crates/node/src/boot/config/tests/resident.rs (default 1, 3 accepted, 0, 8, text and a negative refused)
- AC-2: `the_eviction_chances_reach_the_page_cache_and_default_to_the_plain_clock` in crates/node/src/page_cache_disk.rs

Engine side: lucene-rust PR 687 (`one_chance_is_the_plain_clock`, `hot_pages_left_after_a_scan`: 0 hot pages left after a scan with one chance, 4 with more; provisional, simulation). No store-request or p99 measurement yet, so the default stays 1. NOT-RUN: `scripts/gate.sh`, coverage, mutants; the node tests were not seen red before the code.
