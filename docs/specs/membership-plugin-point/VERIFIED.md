# The membership plugin point: verification

- AC-1: `the_row_is_in_the_catalogue_on_native_and_grpc_only`, `a_manifest_naming_it_loads_on_native_and_grpc_and_is_refused_on_wasm` and `every_point_has_its_exact_ceilings` (ext).
- AC-2: `every_call_and_answer_round_trips`, `golden_bytes`, `malformed_bytes_are_refused` and `a_part_or_a_list_over_its_bound_is_refused_before_it_is_read` (ext).
- AC-3: `start_poll_and_stop_reach_the_plugin_as_the_point_and_answers_come_back`, `an_unchanged_poll_is_none` and `a_failed_call_is_unavailable_and_a_bad_answer_is_malformed` (node, a linked-in plugin).
- AC-4: `five_failures_open_the_breaker_and_an_open_breaker_makes_no_call` (node).
- AC-5: `an_hour_of_polls_costs_one_plugin_call_each_and_asks_the_node_for_nothing` (node: 1,801 plugin calls, no host operation, so no blob request) with `an_hour_of_polls_with_no_change_makes_no_blob_request` (cluster, the meter) and `it_polls_once_a_period_and_clamps_the_period` (the loop).
- AC-6: `a_plugin_provider_is_named_plugin_colon_its_id`, `a_plugin_that_is_missing_refused_or_not_serving_the_point_is_not_a_provider` and `a_plugin_provider_with_no_plugin_system_is_none_and_not_an_error` (node).
- AC-7: NOT-RUN: the wording is reviewed, and the tree checks cover only the links.
- Not covered: a dynamic library or a gRPC server answering this point end to end. NOT-RUN: both carry the bytes through `NativeInstance::call`, which the tests above use; no membership-specific server or library was built.
