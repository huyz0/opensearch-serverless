# Verification

- AC-1: `stock_json_format_fallback_works_without_a_route_parameter` verifies stock JSON response headers, bytes and query behavior across case-insensitive names, empty and unknown values. The test reproduced the original 400 before the implementation.
- AC-2: `a_route_that_declares_format_controls_the_response` checks route-specific response handling, and `unsupported_shared_formats_do_not_execute_the_handler` checks all three alternative formats. `cluster_health_uses_shared_formats_and_cat_health_controls_its_table` checks the actual routes with their separate format handling.
- AC-3: `stock_json_format_fallback_works_without_a_route_parameter` checks strict validation of remaining query parameters. `unsupported_shared_formats_do_not_execute_the_handler` checks ordinary and deferred routes, with handlers that fail the test if dispatched.

Linux verification passed 20 server tests and five local-dispatch tests.
