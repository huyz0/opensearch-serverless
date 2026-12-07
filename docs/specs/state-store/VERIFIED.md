# State store seam: verified

- AC-1: `blob_state_over_the_emulator_passes`, `blob_state_over_the_fs_store_passes`, `blob_state_over_the_s3_client_passes`, `mem_state_passes` in crates/blob/tests/state_conformance.rs
- AC-2: `a_swap_that_ignores_the_generation_is_caught`, `a_create_that_overwrites_is_caught`, `a_listing_that_ignores_the_cursor_is_caught` in crates/blob/tests/state_conformance_faults.rs
- AC-3: `blob_state_over_the_emulator_passes` (the kit checks race_one_applies with 8 racers)
- AC-4: `blob_state_over_the_fs_store_passes` (the kit checks recreate_refuses_old_generation)
- AC-5: `the_adapter_makes_the_requests_the_direct_call_makes` in crates/blob/tests/state_conformance.rs
- AC-6: `a_cursor_before_the_prefix_starts_at_the_prefix` in crates/blob/src/state/mem.rs and `mem_state_passes`
