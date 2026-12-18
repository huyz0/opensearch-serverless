# Metadata on the state store: verified

- AC-1: `put_creates_then_replaces_and_remove_takes_any_generation`, `a_value_over_the_small_read_buffer_is_still_replaced_and_removed`, `a_register_that_keeps_moving_ends_in_an_error_not_a_loop`, `a_failed_read_is_the_callers_error` in crates/blob/tests/state_shaped.rs
- AC-2: `on_the_bucket_each_is_the_one_request_the_direct_call_makes`, `metered_counts_put_as_a_swap_and_remove_as_a_delete_and_passes_them_on` in crates/blob/tests/state_shaped.rs
- AC-3: `the_catalog_on_a_state_store_answers_as_on_the_bucket_with_no_request_to_it` in crates/meta/tests/descriptors/catalog_on_state.rs
- AC-4: `the_catalog_on_a_state_store_answers_as_on_the_bucket_with_no_request_to_it` (state operations equal bucket requests)
- AC-5: `cargo test -p oss-meta`: 349 descriptor-suite tests pass, request counts unchanged
