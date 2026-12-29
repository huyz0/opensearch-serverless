# Verified

Emulator, in-process: counts are exact for the run, timings provisional. The flip waits for the owner's go.

- AC-1: `node_packs_are_on_by_default_and_off_when_asked` in crates/node/src/boot/config/pack_tests.rs
- AC-2: `collection_is_on_with_packs_and_can_be_turned_off` in crates/node/src/boot/config/pack_tests.rs
- AC-3: `the_settings_default_on_with_the_documented_sizes_and_bounds` in crates/node/src/writer/packs.rs
- AC-4: `node_packs_cost_against_the_defaults` in crates/node/tests/commit_cost.rs (ignored, run by hand: [commit-cost-soak VERIFIED](../commit-cost-soak/VERIFIED.md)); `the_first_open_of_a_thousand_packed_shards_costs_what_the_blob_open_does` in crates/node/tests/it/first_search_packs.rs (pack-first-search)
